//! The cluster's record of where its catalog lives: a reserved key in the
//! object store's cluster settings register, written by the first node to
//! start and checked by every node after, so a node set to another
//! metadata backend refuses to start instead of keeping a second catalog.
//!
//! Every node already reads the register once at start, so the check costs
//! no request; the record costs one write in the cluster's life. A cluster
//! with no record that is to keep its catalog on the group is first checked
//! for a catalog in the object store, once: a cluster that ran before the
//! record existed keeps its indices there, and a group catalog beside them
//! would leave them unread.

use oss_blob::BlobStore;
use oss_meta::{ClusterConfig, ConfigValue};

use crate::settings::formed::{FORMED, MEMBERS_FORMED, SHARDS_FORMED};

/// The backend `metadata_on_group` names.
fn backend(metadata_on_group: bool) -> &'static str {
    if metadata_on_group { "group" } else { "blob" }
}

/// Whether the object store under `base` holds any index descriptor.
///
/// # Errors
///
/// The store does not answer.
pub(crate) fn bucket_catalog(store: &dyn BlobStore, base: &str) -> Result<bool, String> {
    // ALLOC: one prefix, once in a cluster's life.
    let prefix = [base, oss_format::DESCRIPTORS_PREFIX].concat();
    let mut found = false;
    // LIST: one key, once in a cluster's life: only a start with no record
    // that would put the catalog on the group asks.
    store
        .list_prefix(&prefix, None, 1, &mut |_, _| found = true)
        .map_err(|e| format!("the object store's catalog: {e}"))?;
    Ok(found)
}

/// Whether the object store under `base` holds a members index: a cluster
/// that ran its leases there.
///
/// # Errors
///
/// The store does not answer.
pub(crate) fn bucket_members(store: &dyn BlobStore, base: &str) -> Result<bool, String> {
    let key = oss_format::members_index_key(base).map_err(|e| e.to_string())?;
    // One HEAD, once in a cluster's life: only a start with no record that
    // would put the leases on the group asks. An index of any size answers.
    let found = store
        .head(&key)
        .map_err(|e| format!("the object store's members index: {e}"))?;
    Ok(found.is_some())
}

/// Whether the object store under `base` holds a shard head: a cluster that
/// kept its shards' registers there. Every shard that commits holds a head
/// first, and head keys (a hex byte, then the shard) sort before the index
/// templates kept under the same prefix, so the first key tells.
///
/// # Errors
///
/// The store does not answer.
pub(crate) fn bucket_shards(store: &dyn BlobStore, base: &str) -> Result<bool, String> {
    // ALLOC: two prefixes, once in a cluster's life.
    let prefix = [base, oss_cluster::heads::HEADS_PREFIX].concat();
    let templates = [prefix.as_str(), "templates/"].concat();
    let mut found = false;
    // LIST: one key, once in a cluster's life: only a start with no record
    // that would put the shards' registers on the group asks.
    store
        .list_prefix(&prefix, None, 1, &mut |key, _| {
            found = !key.starts_with(&templates);
        })
        .map_err(|e| format!("the object store's shard heads: {e}"))?;
    Ok(found)
}

/// Where this node keeps its catalog, its leases and its shards'
/// registers, and how to tell whether the object store already holds each.
pub(crate) struct Homes<'a> {
    /// The catalog on the group.
    pub catalog_on_group: bool,
    /// The leases on the group.
    pub members_on_group: bool,
    /// Whether the bucket holds a catalog.
    pub bucket_catalog: &'a dyn Fn() -> Result<bool, String>,
    /// Whether the bucket holds a members index.
    pub bucket_members: &'a dyn Fn() -> Result<bool, String>,
    /// The shards' registers on the group.
    pub shards_on_group: bool,
    /// Whether the bucket holds a commit register.
    pub bucket_shards: &'a dyn Fn() -> Result<bool, String>,
    /// Whether this node is a stock cluster's member (ADR 0218 section 3,
    /// principle 5): its
    /// record carries `+stock`, and a bucket recorded otherwise is not its
    /// cluster's.
    pub stock: bool,
}

/// The value of the catalog's record for this node: its backend, then
/// `+members` and `+shards` for each later family it keeps on the group. A
/// binary that does not know a family compares the catalog's record, so a
/// family it would keep elsewhere makes it refuse instead of splitting it.
fn catalog_record(homes: &Homes<'_>) -> String {
    let mut value = backend(homes.catalog_on_group).to_owned();
    if homes.members_on_group {
        value.push_str("+members");
    }
    if homes.shards_on_group {
        value.push_str("+shards");
    }
    if homes.stock {
        value.push_str("+stock");
    }
    value
}

/// Whether `record` was written by a stock cluster's member.
pub(crate) fn stock_record(record: &str) -> bool {
    record.split('+').any(|family| family == "stock")
}

/// Records this node's backends in `register` when it holds none, from
/// `read`, the start's read of it, in one write; refuses a node whose
/// backends differ from the ones recorded. A record missing beside an
/// earlier one was left by a binary that kept that family in the bucket,
/// and is recorded as `blob`. With no record at all, a node for the group
/// first asks the bucket whether it holds what would be left behind, and
/// refuses when it does.
///
/// # Errors
///
/// A recorded backend is another, an unrecorded cluster has its catalog,
/// leases or shards' registers in the object store, or the register cannot
/// be written.
pub(crate) fn settle(
    register: &ClusterConfig,
    read: ConfigValue,
    homes: &Homes<'_>,
    buf: &mut [u8],
) -> Result<(), String> {
    let catalog = backend(homes.catalog_on_group);
    let members = backend(homes.members_on_group);
    let shards = backend(homes.shards_on_group);
    let record = catalog_record(homes);
    let move_note =
        "Moving a cluster's metadata needs the cluster down and a copy that is not built";
    let unrecorded = [FORMED, MEMBERS_FORMED, SHARDS_FORMED]
        .iter()
        .all(|key| read.settings.get(key).is_none());
    if unrecorded && homes.catalog_on_group && (homes.bucket_catalog)()? {
        return Err(format!(
            "this cluster keeps its index metadata in the object store and has no record \
             of its backend, but this node has serverless.state.metadata.backend [{catalog}]: \
             set it to [blob]. {move_note}"
        ));
    }
    if unrecorded && homes.members_on_group && (homes.bucket_members)()? {
        return Err(format!(
            "this cluster keeps its node leases in the object store and has no record of \
             their backend, but this node has serverless.state.membership.backend [{members}]: \
             set it to [blob]. {move_note}"
        ));
    }
    if unrecorded && homes.shards_on_group && (homes.bucket_shards)()? {
        return Err(format!(
            "this cluster keeps its shards' commits in the object store and has no record of \
             their backend, but this node has serverless.state.shards.backend [{shards}]: \
             set it to [blob]. {move_note}"
        ));
    }
    let formed = register
        .set_once_each_or(
            &[
                (FORMED, record.as_str()),
                (MEMBERS_FORMED, members),
                (SHARDS_FORMED, shards),
            ],
            Some(backend(false)),
            read,
            buf,
        )
        .map_err(|e| format!("the cluster's metadata backend record: {e}"))?;
    let (Some(formed_record), Some(formed_members), Some(formed_shards)) =
        (formed.first(), formed.get(1), formed.get(2))
    else {
        return Err("the cluster's metadata backend record is incomplete".to_owned());
    };
    let formed_catalog = formed_record.split('+').next().unwrap_or_default();
    if stock_record(formed_record) != homes.stock {
        let (bucket, node) = if homes.stock {
            ("a serverless cluster", "stock")
        } else {
            ("a stock cluster's Rust members", "serverless")
        };
        return Err(format!(
            "this object store holds {bucket}'s indices (record [{formed_record}]), and this \
             node has serverless.node.coordination [{node}]: a bucket serves one kind of \
             cluster, so give this node its own (serverless.node.base or the store)"
        ));
    }
    if formed_shards != shards {
        return Err(format!(
            "this cluster keeps its shards' heads and commits on [{formed_shards}], but this \
             node has serverless.state.shards.backend [{shards}]: set it to [{formed_shards}] \
             on every node. {move_note}"
        ));
    }
    if formed_catalog != catalog {
        return Err(format!(
            "this cluster keeps its index metadata on [{formed_catalog}], but this node has \
             serverless.state.metadata.backend [{catalog}]: set it to [{formed_catalog}] on \
             every node. {move_note}"
        ));
    }
    if formed_members != members {
        return Err(format!(
            "this cluster keeps its node leases on [{formed_members}], but this node has \
             serverless.state.membership.backend [{members}]: set it to [{formed_members}] on \
             every node. {move_note}"
        ));
    }
    if *formed_record != record {
        return Err(format!(
            "this cluster's metadata record [{formed_record}] differs from this binary's \
             [{record}]: another binary version wrote it. A record from an earlier build of \
             the EBS branch means forming the cluster again"
        ));
    }
    Ok(())
}

/// The switches read at start that a cluster where every index is `ebs`
/// (the shards' registers on the group) needs on: copy confirmations and
/// the quorum write log, its replica and its writes.
pub(crate) const EBS_ONLY_SWITCHES: [&str; 3] = [
    "serverless.copies.holder.enabled",
    "serverless.wal.node_log.quorum.replica.enabled",
    "serverless.wal.node_log.quorum.enabled",
];

/// The start's read of the register, with each of [`EBS_ONLY_SWITCHES`] it
/// does not set taken as `true` when the shards' registers are on the
/// group: a new all-`ebs` cluster starts with no setting written first, and
/// [`keep_ebs_on`] then stores them. A value the register sets still wins,
/// so one turned off is refused at start as before.
pub(crate) struct EbsOnlyDefaults<'a> {
    /// The register as the start read it.
    pub held: &'a dyn oss_types::settings::Source,
    /// Whether the shards' registers are on the group.
    pub shards: bool,
}

impl oss_types::settings::Source for EbsOnlyDefaults<'_> {
    fn value(&self, key: &str) -> Option<&str> {
        self.held
            .value(key)
            .or_else(|| (self.shards && EBS_ONLY_SWITCHES.contains(&key)).then_some("true"))
    }

    fn with_prefix(&self, prefix: &str) -> Vec<(&str, &str)> {
        let mut out = self.held.with_prefix(prefix);
        if self.shards {
            for key in EBS_ONLY_SWITCHES {
                if key.starts_with(prefix) && self.held.value(key).is_none() {
                    out.push((key, "true"));
                }
            }
            out.sort_unstable();
        }
        out
    }
}

/// Stores, on a node whose shards' registers are on the group (`shards`),
/// `serverless.storage.ebs.enabled: true` when `held`, the start's read,
/// does not hold it, and each of [`EBS_ONLY_SWITCHES`] `held` does not set:
/// every index there is `ebs`, the copy shape check and the repair walk
/// follow the stored switch, and the cluster settings then show what the
/// nodes run with. One write, once in a cluster's life: the cluster
/// settings refuse turning any of them off there.
///
/// # Errors
///
/// The register cannot be written.
pub(crate) fn keep_ebs_on(
    register: &ClusterConfig,
    shards: bool,
    held: &dyn oss_types::settings::Source,
    buf: &mut [u8],
) -> Result<bool, String> {
    if !shards {
        return Ok(false);
    }
    let switch = &crate::copies_setting::STORAGE_EBS_ENABLED;
    // ALLOC: at most four keys, once in a cluster's life.
    let mut writes: Vec<(&str, Option<&str>)> = Vec::new();
    if switch.get(held) != Ok(true) {
        writes.push((switch.key(), Some("true")));
    }
    for key in EBS_ONLY_SWITCHES {
        if held.value(key).is_none() {
            writes.push((key, Some("true")));
        }
    }
    if writes.is_empty() {
        return Ok(false);
    }
    register
        .update(&writes, buf)
        .map_err(|e| format!("storing the switches every index on node disks needs: {e}"))?;
    Ok(true)
}

#[cfg(test)]
#[path = "formation_tests.rs"]
mod tests;
