//! Opening a shard on its first write: win its head and open it under the
//! head's term.
//!
//! Ported from the open path of `ShardReconciler` in huyz0/OpenSearch
//! `feature/serverlessshell`, for a shard no writer has published yet.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::heads::{Acquisition, ShardHeadStore, TransferRead};
use oss_format::{ShardHead, ShardKey, ShardRef};
use oss_meta::DescriptorStore;
use oss_writer::bulk::IndexInfo;
use oss_writer::mapping::MappingInterner;

use super::prepare::standby::{Standby, restore_standby};
use oss_mem::MemoryBudget;

mod adopt;
mod context_aware;
pub(crate) mod grouping_script;

/// Whether a descriptor's settings turn context-aware segments on.
pub(crate) fn context_aware_enabled(settings: &[u8]) -> bool {
    context_aware::of(settings).is_some()
}
mod contract;
mod ebs;
mod handed;
mod locks;
mod restore;
mod role;
mod taken;
use super::takeover::Opening;
use super::{ModuleLoader, Takeover, WriterRole, publish_age_of};
pub use adopt::WARM_FETCH_MAX_BYTES;
pub use contract::{HandOver, OpenRefused, ShardOpener};
pub(super) use locks::OpenLocks;

/// Reads a bucket member's latest commit and its version: the bucket and the
/// index uuid in, `None` before the member's first commit.
pub type MemberCommitRead =
    Arc<dyn Fn(&str, &str) -> Result<Option<(Vec<u8>, u64)>, String> + Send + Sync>;

/// Opens shards whose head this process wins and which hold no commit yet.
pub struct HeadOpener {
    heads: Arc<ShardHeadStore>,
    descriptors: Arc<DescriptorStore>,
    store: Arc<dyn BlobStore>,
    base: String,
    node_id: String,
    ephemeral_id: String,
    buffer_bytes: usize,
    takeover: Option<Takeover>,
    /// Opens a taken shard from the newest commit its predecessor logged.
    open_from_logged: bool,
    member_commit: Option<MemberCommitRead>,
    modules: Option<Arc<dyn ModuleLoader>>,
    /// The parsed mappings of the shards this opener opened, shared by text.
    mappings: MappingInterner,
}

impl HeadOpener {
    /// An opener for process `ephemeral_id` of node `node_id`, reading
    /// registers and descriptors through buffers of `buffer_bytes`.
    pub fn new(
        heads: Arc<ShardHeadStore>,
        descriptors: Arc<DescriptorStore>,
        store: Arc<dyn BlobStore>,
        base: &str,
        node_id: &str,
        ephemeral_id: &str,
        buffer_bytes: usize,
    ) -> Self {
        Self {
            heads,
            descriptors,
            store,
            // ALLOC: three names, once a node.
            base: base.to_owned(),
            node_id: node_id.to_owned(),
            ephemeral_id: ephemeral_id.to_owned(),
            buffer_bytes,
            takeover: None,
            open_from_logged: false,
            member_commit: None,
            modules: None,
            mappings: MappingInterner::new(),
        }
    }

    /// Loads the modules an index's pins name when a shard of it opens. An
    /// index with a pin is not opened without it.
    #[must_use]
    pub fn with_modules(mut self, loader: Arc<dyn ModuleLoader>) -> Self {
        self.modules = Some(loader);
        self
    }

    /// Reads the commit of a bucket member from its bucket's manifest, where
    /// a shard of its own would have a register.
    #[must_use]
    pub fn with_member_commits(mut self, read: MemberCommitRead) -> Self {
        self.member_commit = Some(read);
        self
    }

    /// How many distinct parsed mappings the shards this opener opened hold.
    #[must_use]
    pub fn shared_mappings(&self) -> usize {
        self.mappings.live()
    }

    /// Lets this opener take over shards that have a history: restore the
    /// published commit and replay the head's writers. Without it such a
    /// shard is refused.
    #[must_use]
    pub fn with_takeover(mut self, takeover: Takeover) -> Self {
        self.takeover = Some(takeover);
        self
    }

    /// Has a taken shard open from the newest commit its predecessor logged,
    /// when that is newer than the register's and its packs are still named.
    #[must_use]
    pub fn with_open_from_logged(mut self, on: bool) -> Self {
        self.open_from_logged = on;
        self
    }
}

const TAKEOVER: &str = "takeover of a shard with a history is not supported by this node yet";

impl ShardOpener for HeadOpener {
    fn open(&self, role: &WriterRole, index: &IndexInfo, shard: u32) -> Result<(), OpenRefused> {
        self.open_shard_with(role, index, shard, None)
    }

    fn ephemeral_id(&self) -> Option<&str> {
        Some(&self.ephemeral_id)
    }

    fn standby(
        &self,
        at: &ShardRef<'_>,
        budget: (&MemoryBudget, u64),
    ) -> Result<Option<Standby>, String> {
        let registers = self.descriptors.registers().as_ref();
        restore_standby(
            registers,
            self.store.as_ref(),
            &self.base,
            at,
            self.buffer_bytes,
            budget,
        )
    }

    fn standby_on_disks(
        &self,
        role: &WriterRole,
        at: &ShardRef<'_>,
        budget: (&MemoryBudget, u64),
        from: Option<&str>,
    ) -> Result<Option<Standby>, String> {
        self.standby_kept(role, at, budget, from)
    }

    fn give_back(&self, index: &str, uuid: &str, shard: u32, term: i64) -> bool {
        // A failed release leaves the head this node's: the next write wakes
        // or takes it as it would have.
        self.heads
            .release(index, shard, &self.node_id, &self.ephemeral_id, term, uuid)
            .unwrap_or(false)
    }

    fn hand_over_read(
        &self,
        (index, uuid, shard): (&str, &str, u32),
        term: i64,
        to_node: &str,
    ) -> Option<TransferRead> {
        let from = (self.node_id.as_str(), self.ephemeral_id.as_str());
        // A read that failed hands nothing over: the shard is given back
        // and moves cold, as a head that moved does.
        self.heads
            .transfer_read(index, shard, from, term, uuid, to_node)
            .ok()
            .flatten()
    }

    fn hand_over(&self, read: TransferRead, to: (&str, &str)) -> HandOver {
        match self.heads.transfer_swap(read, to) {
            Ok(Some(head)) => HandOver::Done(head),
            Ok(None) => HandOver::Cannot,
            Err(_) => HandOver::Unknown,
        }
    }

    fn open_handed(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<bool, OpenRefused> {
        self.open_handed_here(role, index, shard)
    }

    fn open_handed_as(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
        head: ShardHead,
        generation: Option<u64>,
    ) -> Result<bool, OpenRefused> {
        self.open_handed_from(role, index, shard, head, generation)
    }
}

impl HeadOpener {
    /// Opens the shard, under `handed` when its head was already read as
    /// handed here.
    pub(super) fn open_shard_with(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
        handed: Option<adopt::Transferred>,
    ) -> Result<(), OpenRefused> {
        // A shard its copy gate holds back is not taken, before any read or
        // head: nothing it took could be published. One handed over is
        // checked by the takeover, which knows whether it publishes.
        if handed.is_none()
            && let Some(publishing) = &role.publishing
            // ALLOC: one key an open.
            && !publishing.copies_ready(&(index.uuid.clone(), shard), &index.name)
        {
            return Err(OpenRefused::from(
                oss_writer::publish::PublishError::CopiesShort.to_string(),
            ));
        }
        // ALLOC: one buffer a shard opened, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let record = self
            .descriptors
            .get(&index.name, &mut buf)
            .map_err(|e| e.to_string())?
            .filter(|record| record.uuid == index.uuid)
            .ok_or_else(|| {
                // ALLOC: error path; one message.
                format!("[{}] is no longer the index this write named", index.name)
            })?;
        // A unit a split retired is refused before any head is taken.
        let layout = super::split::fence(record.unit_layout, &index.name, shard)?;
        // The modules a pin names are read before the head is claimed: a node
        // that cannot run a pin never fences a shard it cannot serve.
        let pinned = match &self.modules {
            Some(loader) => loader
                .load(record.settings, &index.name)
                .map_err(OpenRefused::from)?,
            None => None,
        };
        // Refused before any head is taken; opened as decided here.
        let decided = role.decide_ebs(index, shard, &record)?;
        let index = decided.as_ref().unwrap_or(index);
        let ebs = index.ebs;
        // Its gates keep the writer's own copy, whatever the cache says.
        let on_disks = oss_format::on_node_disks(&record);
        if on_disks {
            role.note_on_disks(&index.uuid);
        }
        // An index on node disks never joins a bucket (docs/specs/ebs-accept):
        // a record saying both is refused, never read from the object store,
        // before this node takes a head.
        if on_disks && record.bucket.is_some() {
            return Err(format!(
                "[{}][{shard}] is kept on node disks and names a shared bucket",
                index.name
            )
            .into());
        }
        // The analyzers the index defines are built before the head is
        // claimed too: a descriptor this node cannot build is refused, never
        // indexed with the standard analyzer.
        let analysis = oss_doc::lucene::custom::from_descriptor(record.settings)
            .map_err(|e| format!("[{}] analysis settings: {e}", index.name))?
            .map(Arc::new);
        let (ours, handed) = match handed {
            Some(handed) => (None, Some(handed)),
            None => {
                let slept = role.take_asleep(&index.uuid, shard);
                let ours = self.still_ours(index, shard, slept);
                // A new head is not taken while an old build is alive; one
                // still ours, or handed over after a prepare, opens.
                if ours.is_none()
                    && let Some(why) = role.refuse_fleet(&index.name, shard, on_disks)
                {
                    return Err(OpenRefused::from(why));
                }
                // A bucket member's head is never handed over.
                let handed = (ours.is_none() && record.bucket.is_none())
                    .then(|| self.transferred(role, index, shard))
                    .flatten();
                (ours, handed)
            }
        };
        // The commit the old holder's word named, when the standby holds it.
        let mut handed = handed;
        let known = handed.as_mut().and_then(|h| h.register.take());
        let woke = ours.is_some();
        // A take of a shard on node disks needs its keeper: refused before
        // any head is taken, so no writer is fenced for nothing.
        if on_disks && !woke && handed.is_none() {
            self.taken_ready(role, index, shard)?;
        }
        let won = match ours.or_else(|| handed.as_ref().map(|t| t.head.clone())) {
            Some(head) => Acquisition::Won {
                head,
                taken_from: None,
            },
            None if ebs => self.acquire_ebs(role, index, shard)?,
            None => self
                .heads
                .acquire(
                    &index.name,
                    shard,
                    &self.node_id,
                    &self.ephemeral_id,
                    Some(&index.uuid),
                )
                .map_err(|e| OpenRefused::from(e.to_string()))?,
        };
        let (head, predecessor) = match won {
            Acquisition::Won { head, taken_from } => (head, taken_from),
            Acquisition::HeldByAnother(other) => {
                return Err(OpenRefused {
                    reason: format!(
                        "[{}][{shard}] is owned by node [{}]",
                        index.name,
                        other.owner_node_id.as_deref().unwrap_or("unknown")
                    ),
                    holder: other.owner_node_id.filter(|n| *n != self.node_id),
                });
            }
        };
        // Read again once the head is won: a split may have switched since.
        super::split::settle_claimed(layout.as_ref(), &self.descriptors, index, shard)?;
        let at = ShardRef {
            index: &index.name,
            uuid: &index.uuid,
            shard,
        };
        // A member of a bucket has its commit in the bucket's manifest, and no register.
        let member = match (record.bucket.as_deref(), &self.member_commit) {
            (Some(bucket), Some(read)) => Some(read(bucket, &index.uuid)?),
            _ => None,
        };
        let bucketed = member.is_some();
        // The register as read once: its bytes and generation, for a logged
        // commit to be judged against and swapped in over.
        let register = if bucketed {
            None
        } else if known.is_some() {
            known
        } else {
            let key = at.manifest_key(&self.base).map_err(|e| e.to_string())?;
            // ALLOC: one buffer a shard opened, buffer_bytes.
            let mut reg = vec![0u8; self.buffer_bytes];
            let read = self
                .descriptors
                .registers()
                .read(&key, &mut reg)
                .map_err(|e| e.to_string())?;
            read.map(|r| {
                reg.truncate(r.len);
                (reg, r.generation)
            })
        };
        let member = member.flatten();
        let committed = member.is_some() || register.is_some();
        let history = committed || !head.writers.is_empty();
        if let Some(why) = role.refuse_open(ebs) {
            return Err(format!("[{}][{shard}] {why}", index.name).into());
        }
        if history && self.takeover.is_none() && handed.is_none() {
            return Err(format!("[{}][{shard}]: {TAKEOVER}", index.name).into());
        }
        let mapping = if pinned.is_some() {
            self.mappings.get_pinned(record.mapping.as_deref())
        } else {
            self.mappings.get(record.mapping.as_deref())
        }
        .map_err(|e| e.failed_to_parse().to_string())?;
        // The interner shares a mapping by its text; an index with its own mapping limits
        // gets a copy that keeps them.
        let limits = oss_writer::mapping::Limits::of_settings(record.settings);
        let mapping = if mapping.limits() == limits {
            mapping
        } else {
            // ALLOC: one mapping copy a shard opened on an index that sets its own limits.
            Arc::new(mapping.as_ref().clone().with_limits(limits))
        };
        let age = publish_age_of(record.settings);
        let tenancy = super::tenancy::tenancy_of(record.settings);
        if !tenancy.is_empty() {
            role.note_tenancy(&index.name, &tenancy);
        }
        #[cfg(feature = "reader")]
        let unmapped_as_text = super::percolator_check::maps_unmapped_as_text(record.settings);
        #[cfg(not(feature = "reader"))]
        let unmapped_as_text = false;
        let opening = Opening {
            mapping,
            modules: pinned.as_deref(),
            analysis,
            unmapped_as_text,
            format: super::stored_codec::of(record.settings),
            gc_deletes: super::delete_retention::of(record.settings),
            context_aware: context_aware::of(record.settings),
        };
        // This node's own log, read for an earlier open, names the epochs it
        // had then; the node has written into later ones since, and a shard it
        // lets go of and opens again must replay them too.
        if let Some(takeover) = &self.takeover
            && head.writers.contains(&self.node_id)
        {
            takeover.predecessors.forget(&self.node_id);
        }
        let adopting = self
            .takeover
            .as_ref()
            .filter(|_| self.open_from_logged && !ebs && !on_disks && !bucketed)
            .filter(|_| !head.writers.is_empty())
            .and_then(|takeover| {
                let shard_key =
                    ShardKey::new(index.uuid.as_str(), shard, Some(index.name.as_str()));
                super::open_logged::choose(
                    takeover,
                    &shard_key,
                    &head.writers,
                    head.term,
                    register.as_ref().map(|(bytes, g)| (bytes.as_slice(), *g)),
                )
            });
        if let Some(handed) = handed {
            // On node disks: what the standby lacks is kept from holders, the
            // old holder first, and read from local copies.
            let (local, seed) = if on_disks {
                let from = handed.from.clone();
                self.keep_taken(role, &at, register.as_ref(), (false, from.as_deref()))?
            } else {
                (None, None)
            };
            let reads = (&at, register, local.as_deref());
            self.open_transferred(role, (index, shard), handed, opening, reads)?;
            self.seed_taken(role, &at, seed);
        } else {
            match self.takeover.as_ref().filter(|_| history) {
                None => role
                    .open_shard_from(index, shard, head.term, opening, |_| Ok(()), |_| Ok(None))
                    .map(|_| ())?,
                // On node disks: kept from holders, restored from local copies.
                // A shard woken here restores the sets this node kept.
                Some(takeover) if on_disks => {
                    let register = register.as_ref();
                    let taken = predecessor.as_deref();
                    let (local, seed) = self.keep_taken(role, &at, register, (woke, taken))?;
                    role.open_taken(index, shard, &head, opening, (takeover, None), |dir| {
                        self.restore_local(dir, &at, register, local.as_deref())
                    })?;
                    self.seed_taken(role, &at, seed);
                }
                Some(takeover) => {
                    let first = role.open_taken(
                        index,
                        shard,
                        &head,
                        opening.clone(),
                        (takeover, adopting.as_ref()),
                        |dir| self.restore_into(dir, &at, bucketed, &member, adopting.as_ref()),
                    );
                    match (first, adopting.is_some()) {
                        // A logged commit that did not open, restore or swap is a
                        // hint that failed: once more, from the register alone.
                        (Err(_), true) => role.open_taken(
                            index,
                            shard,
                            &head,
                            opening,
                            (takeover, None),
                            |dir| self.restore_into(dir, &at, bucketed, &member, None),
                        )?,
                        (first, _) => first?,
                    }
                }
            }
        }
        role.set_publish_age(&index.uuid, shard, age);
        role.count_opened(&index.name, &index.uuid, shard);
        role.forget_prepared(&index.uuid, shard);
        if woke {
            role.woke(&index.uuid, shard);
        }
        Ok(())
    }
}
