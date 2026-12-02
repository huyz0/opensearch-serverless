//! Opening a shard on its first write: win its head and open it under the
//! head's term.
//!
//! Ported from the open path of `ShardReconciler` in huyz0/OpenSearch
//! `feature/serverlessshell`, for a shard no writer has published yet.

use std::sync::Arc;

use lucene_store::ByteBuffersDirectory;
use oss_blob::BlobStore;
use oss_cluster::heads::{Acquisition, ShardHeadStore};
use oss_format::{ShardKey, ShardRef};
use oss_meta::DescriptorStore;
use oss_writer::bulk::IndexInfo;
use oss_writer::mapping::MappingInterner;

use std::sync::Mutex;

use super::prepare::standby::{Standby, restore_standby};
use oss_mem::MemoryBudget;

mod adopt;
mod locks;
use super::takeover::Opening;
use super::{ModuleLoader, ShardSlot, Takeover, WriterRole, lock, publish_age_of};
pub use adopt::WARM_FETCH_MAX_BYTES;
pub(super) use locks::OpenLocks;
use oss_writer::takeover::{restore, restore_value};

/// Why a shard cannot be opened here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRefused {
    /// Why, as a message.
    pub reason: String,
    /// The live node whose head holds the shard, when that is why.
    pub holder: Option<String>,
}

impl std::fmt::Display for OpenRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl From<String> for OpenRefused {
    fn from(reason: String) -> Self {
        Self {
            reason,
            holder: None,
        }
    }
}

/// What a role asks when a write names a shard it does not hold.
pub trait ShardOpener: Send + Sync {
    /// Opens `shard` of `index` on `role`.
    ///
    /// # Errors
    ///
    /// Why the shard cannot be held here, with the holder when another live
    /// node holds it.
    fn open(&self, role: &WriterRole, index: &IndexInfo, shard: u32) -> Result<(), OpenRefused>;

    /// Gives back the head of a shard this node closed at `term`, when it
    /// still names this process; whether it did. An opener with no head to
    /// give back answers false.
    fn give_back(&self, _index: &str, _uuid: &str, _shard: u32, _term: i64) -> bool {
        false
    }

    /// Hands the head of a shard this node holds at `term` to process
    /// `to` (node and ephemeral id) in one swap: `Some(true)` when it did,
    /// `Some(false)` when the swap may have landed before its answer was
    /// lost, `None` when the head cannot be handed over (an opener with no
    /// heads, a bucket member, a head that no longer names this process).
    fn hand_over(&self, _at: (&str, &str, u32), _term: i64, _to: (&str, &str)) -> Option<bool> {
        None
    }

    /// The ephemeral id of the process this opener takes heads as; `None`
    /// for an opener that takes no heads.
    fn ephemeral_id(&self) -> Option<&str> {
        None
    }

    /// Restores the commit shard `at`'s register names into a standby, its
    /// bytes reserved from `budget` and at most the bound given with it. An
    /// opener that reads no store keeps none.
    ///
    /// # Errors
    ///
    /// No memory for the standby.
    fn standby(
        &self,
        _at: &ShardRef<'_>,
        _budget: (&MemoryBudget, u64),
    ) -> Result<Option<Standby>, String> {
        Ok(None)
    }
}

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
        self.open_shard(role, index, shard)
    }

    fn ephemeral_id(&self) -> Option<&str> {
        Some(&self.ephemeral_id)
    }

    fn standby(
        &self,
        at: &ShardRef<'_>,
        budget: (&MemoryBudget, u64),
    ) -> Result<Option<Standby>, String> {
        let store = self.store.as_ref();
        restore_standby(store, &self.base, at, self.buffer_bytes, budget)
    }

    fn give_back(&self, index: &str, uuid: &str, shard: u32, term: i64) -> bool {
        // A failed release leaves the head this node's: the next write wakes
        // or takes it as it would have.
        self.heads
            .release(index, shard, &self.node_id, &self.ephemeral_id, term, uuid)
            .unwrap_or(false)
    }

    fn hand_over(&self, at: (&str, &str, u32), term: i64, to: (&str, &str)) -> Option<bool> {
        self.transfer_head(at, term, to)
    }
}

impl HeadOpener {
    /// Restores into `dir` the commit a taken shard opens from: the logged
    /// one `from`, a bucket member's, or the register's.
    fn restore_into(
        &self,
        dir: &ByteBuffersDirectory,
        at: &ShardRef<'_>,
        bucketed: bool,
        member: &Option<(Vec<u8>, u64)>,
        from: Option<&super::open_logged::Adopting>,
    ) -> Result<(), String> {
        // ALLOC: one buffer a restore, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let store = self.store.as_ref();
        match (bucketed, member, from) {
            // The logged commit is the one restored, and the one the publish
            // then swaps in over the register read.
            (false, _, Some(a)) => restore_value(
                store,
                &self.base,
                at,
                &a.candidate.manifest,
                a.candidate.generation,
                dir,
                &mut buf,
            )
            .map(|_| ()),
            (true, Some((value, version)), _) => {
                restore_value(store, &self.base, at, value, *version, dir, &mut buf).map(|_| ())
            }
            // A member with no commit yet restores nothing.
            (true, None, _) => Ok(()),
            (false, _, None) => restore(store, &self.base, at, dir, &mut buf).map(|_| ()),
        }
        .map_err(|e| e.to_string())
    }

    fn open_shard(
        &self,
        role: &WriterRole,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<(), OpenRefused> {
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
        let slept = role.take_asleep(&index.uuid, shard);
        let ours = self.still_ours(index, shard, slept);
        let woke = ours.is_some();
        // A bucket member's head is never handed over.
        let handed = (!woke && record.bucket.is_none())
            .then(|| self.transferred(role, index, shard))
            .flatten();
        let won = match ours.or_else(|| handed.as_ref().map(|t| t.head.clone())) {
            Some(head) => Acquisition::Won {
                head,
                taken_from: None,
            },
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
        let head = match won {
            Acquisition::Won { head, .. } => head,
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
        } else {
            let key = at.manifest_key(&self.base).map_err(|e| e.to_string())?;
            // ALLOC: one buffer a shard opened, buffer_bytes.
            let mut reg = vec![0u8; self.buffer_bytes];
            let read = self
                .store
                .read_register(&key, &mut reg)
                .map_err(|e| e.to_string())?;
            read.map(|r| {
                reg.truncate(r.len);
                (reg, r.generation)
            })
        };
        let member = member.flatten();
        let committed = member.is_some() || register.is_some();
        let history = committed || !head.writers.is_empty();
        if history && self.takeover.is_none() && handed.is_none() {
            return Err(format!("[{}][{shard}]: {TAKEOVER}", index.name).into());
        }
        let mapping = if pinned.is_some() {
            self.mappings.get_pinned(record.mapping.as_deref())
        } else {
            self.mappings.get(record.mapping.as_deref())
        }
        .map_err(|e| e.failed_to_parse().to_string())?;
        let age = publish_age_of(record.settings);
        let tenancy = super::tenancy::tenancy_of(record.settings);
        if !tenancy.is_empty() {
            role.note_tenancy(&index.name, &tenancy);
        }
        let opening = Opening {
            mapping,
            modules: pinned.as_deref(),
        };
        let adopting = self
            .takeover
            .as_ref()
            .filter(|_| self.open_from_logged && !bucketed && !head.writers.is_empty())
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
            self.open_transferred(role, (index, shard), handed, opening, (&at, register))?;
        } else {
            match self.takeover.as_ref().filter(|_| history) {
                None => role
                    .open_shard_from(index, shard, head.term, opening, |_| Ok(()), |_| Ok(None))
                    .map(|_| ())?,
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
        role.forget_prepared(&index.uuid, shard);
        if woke {
            role.woke(&index.uuid, shard);
        }
        Ok(())
    }
}

impl WriterRole {
    /// Asks `opener` to open a shard a write names and this node does not
    /// hold.
    #[must_use]
    pub fn with_opener(mut self, opener: Arc<dyn ShardOpener>) -> Self {
        self.opener = Some(opener);
        self
    }

    /// Hands the shards this role opens `models`, the node's resident k-NN
    /// models; only the first call counts.
    pub fn set_models(&self, models: Arc<dyn oss_doc::lucene::ModelLookup>) {
        let _ = self.models.set(models);
    }

    /// The held shard, opened first through the opener when it is not held.
    pub(super) fn slot_or_open(
        &self,
        index: &IndexInfo,
        shard: u32,
    ) -> Result<Arc<Mutex<ShardSlot>>, OpenRefused> {
        if let Some(slot) = self.slot(&index.uuid, shard) {
            return Ok(slot);
        }
        let not_open = || {
            OpenRefused::from(format!(
                // ALLOC: error path; one message.
                "cannot index into [{}][{shard}]: not open on this node",
                index.name
            ))
        };
        let opener = self.opener.as_ref().ok_or_else(not_open)?;
        let _opening = lock(self.opening.stripe(&index.uuid, shard));
        // Another group may have opened it while this one waited.
        if let Some(slot) = self.slot(&index.uuid, shard) {
            return Ok(slot);
        }
        // With a cap, opens go one at a time: the cap is read, then spent.
        let _admitting = self
            .cap
            .get()
            .filter(|c| c.max > 0)
            .map(|_| lock(&self.opening.admitting));
        self.admit_open(index, shard)?;
        // A shard woken and put to sleep again before it is looked up is
        // woken again; a threshold near zero is the only way to see it.
        for _ in 0..3 {
            opener.open(self, index, shard)?;
            if let Some(slot) = self.slot(&index.uuid, shard) {
                return Ok(slot);
            }
        }
        Err(not_open())
    }
}

impl WriterRole {
    /// Holds `shard` of `index`, opening it through the opener when it is
    /// not held: the take a write would make, made without one.
    ///
    /// # Errors
    ///
    /// Why the shard cannot be held here.
    pub fn hold(&self, index: &IndexInfo, shard: u32) -> Result<(), OpenRefused> {
        self.slot_or_open(index, shard).map(|_| ())
    }
}
