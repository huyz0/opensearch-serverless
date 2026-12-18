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

use crate::settings::formed::FORMED;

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

/// Records this node's backend in `register` when it holds none, from
/// `read`, the start's read of it; refuses a node whose backend differs
/// from the one recorded. With no record, a node for the group first asks
/// `bucket_catalog` whether the object store holds a catalog, and refuses
/// when it does.
///
/// # Errors
///
/// The recorded backend is another, an unrecorded cluster has its catalog
/// in the object store, or the register cannot be written.
pub(crate) fn settle(
    register: &ClusterConfig,
    read: ConfigValue,
    (metadata_on_group, bucket_catalog): (bool, &dyn Fn() -> Result<bool, String>),
    buf: &mut [u8],
) -> Result<(), String> {
    let mine = backend(metadata_on_group);
    if metadata_on_group && read.settings.get(FORMED).is_none() && bucket_catalog()? {
        return Err(format!(
            "this cluster keeps its index metadata in the object store and has no record \
             of its backend, but this node has serverless.state.metadata.backend [{mine}]: \
             set it to [blob]. Moving a cluster's metadata needs the cluster down and a \
             copy that is not built"
        ));
    }
    let formed = register
        .set_once(FORMED, mine, read, buf)
        .map_err(|e| format!("the cluster's metadata backend record: {e}"))?;
    if formed == mine {
        return Ok(());
    }
    Err(format!(
        "this cluster keeps its index metadata on [{formed}], but this node has \
         serverless.state.metadata.backend [{mine}]: set it to [{formed}] on every node. \
         Moving a cluster's metadata needs the cluster down and a copy that is not built"
    ))
}

#[cfg(test)]
#[path = "formation_tests.rs"]
mod tests;
