//! The new owner's side of a warm move: a writer about to hand a busy shard
//! to this node asks it to prepare the shard first, and this node restores
//! the shard's published commit into a standby and remembers the term and
//! commit generation it was asked for, a while.
//! Docs: docs/specs/placement-warm-move.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use oss_format::ShardRef;
use oss_mem::MemoryBudget;

use super::{Key, WriterRole, lock, now_millis};

pub(super) mod standby;

pub use standby::Standby;

/// How long a prepared shard is remembered when no transfer follows.
pub const PREPARED_MILLIS: u64 = 30_000;

/// The most shards prepared at once, each with at most one standby.
pub const PREPARED_KEPT: usize = 32;

/// The longest index name or uuid a prepare may name, in bytes; uuids are
/// 22 and index names at most 255.
pub const PREPARED_NAME_BYTES: usize = 255;

/// The most bytes one standby restores; a larger commit opens cold.
pub const STANDBY_MAX_BYTES: u64 = 512 << 20;

/// The shards this node was asked to prepare.
pub(super) struct Prepared {
    shards: Mutex<HashMap<Key, Prep>>,
    /// How long an entry is kept, in milliseconds.
    kept_millis: AtomicU64,
    /// What standbys are charged to; none are restored without it.
    budget: OnceLock<MemoryBudget>,
    /// Handed-over shards opened from a standby, and from the whole commit.
    warm_opens: AtomicU64,
    cold_opens: AtomicU64,
}

impl Default for Prepared {
    fn default() -> Self {
        Self {
            shards: Mutex::default(),
            kept_millis: AtomicU64::new(PREPARED_MILLIS),
            budget: OnceLock::new(),
            warm_opens: AtomicU64::new(0),
            cold_opens: AtomicU64::new(0),
        }
    }
}

/// What a prepare named, its standby, and until when it is kept.
struct Prep {
    term: i64,
    generation: i64,
    until: u64,
    standby: Option<Standby>,
}

impl WriterRole {
    /// Prepares shard `shard` of index `index_name`, incarnation
    /// `index_uuid`, held elsewhere at `term` with its commit at
    /// `generation`, for a hand-over to this node: restores the commit the
    /// register names into a standby when standbys have a budget, and
    /// answers this process's ephemeral id, or why not (no opener that takes
    /// heads, the shard held here already, a name too long, a newer term
    /// prepared, too many prepared, or the standby not restored). The shard
    /// may be taken here between the check and the entry; what adopts a
    /// prepared shard reads its head, so such an entry is only ever unused.
    ///
    /// # Errors
    ///
    /// Why this node will not prepare the shard.
    pub fn prepare(
        &self,
        (index_name, index_uuid): (&str, &str),
        shard: u32,
        term: i64,
        generation: i64,
    ) -> Result<String, String> {
        let Some(opener) = self.opener.as_ref() else {
            return Err("this node takes no shard heads".to_owned());
        };
        let Some(ephemeral) = opener.ephemeral_id() else {
            return Err("this node takes no shard heads".to_owned());
        };
        if index_uuid.len() > PREPARED_NAME_BYTES || index_name.len() > PREPARED_NAME_BYTES {
            return Err("the index name or uuid is too long".to_owned());
        }
        if self.held(index_uuid, shard) {
            return Err("the shard is held here already".to_owned());
        }
        // ALLOC: one key a prepare, of at most PREPARED_NAME_BYTES.
        let key: Key = (index_uuid.to_owned(), shard);
        self.room_for(&key, term, now_millis())?;
        // The restore runs outside the lock: it reads the store.
        let standby = match self.prepared.budget.get() {
            Some(budget) => {
                let at = ShardRef {
                    index: index_name,
                    uuid: index_uuid,
                    shard,
                };
                Some(opener.standby(&at, (budget, STANDBY_MAX_BYTES))?)
            }
            None => None,
        };
        let now = now_millis();
        self.room_for(&key, term, now)?;
        let kept = self.prepared.kept_millis.load(Ordering::Relaxed);
        lock(&self.prepared.shards).insert(
            key,
            Prep {
                term,
                generation,
                until: now.saturating_add(kept),
                standby,
            },
        );
        // ALLOC: the id, once an answer.
        Ok(ephemeral.to_owned())
    }

    /// Whether `key` may be prepared at `term` now: expired entries are
    /// dropped first, a live entry at a newer term refuses, and a new key
    /// past the cap refuses.
    fn room_for(&self, key: &Key, term: i64, now: u64) -> Result<(), String> {
        let mut shards = lock(&self.prepared.shards);
        shards.retain(|_, p| p.until > now);
        match shards.get(key) {
            Some(p) if p.term > term => Err("the shard is prepared at a newer term".to_owned()),
            Some(_) => Ok(()),
            None if shards.len() >= PREPARED_KEPT => {
                Err("too many shards are being prepared here".to_owned())
            }
            None => Ok(()),
        }
    }

    /// The term and commit generation shard `shard` of `index_uuid` was
    /// prepared for, when it was and that is not yet expired.
    pub fn prepared(&self, index_uuid: &str, shard: u32) -> Option<(i64, i64)> {
        let now = now_millis();
        let shards = lock(&self.prepared.shards);
        // ALLOC: one key for the lookup.
        shards
            .get(&(index_uuid.to_owned(), shard))
            .filter(|p| p.until > now)
            .map(|p| (p.term, p.generation))
    }

    /// The register generation and bytes of the standby of shard `shard` of
    /// `index_uuid`, when it was prepared with one and that is not expired.
    pub fn standby_of(&self, index_uuid: &str, shard: u32) -> Option<(u64, usize)> {
        let now = now_millis();
        let shards = lock(&self.prepared.shards);
        // ALLOC: one key for the lookup.
        shards
            .get(&(index_uuid.to_owned(), shard))
            .filter(|p| p.until > now)
            .and_then(|p| p.standby.as_ref())
            .map(|s| (s.generation, s.reserved.bytes()))
    }

    /// Drops the prepared shards whose time is up, returning their standbys'
    /// memory: the publish timer's call.
    pub fn drop_expired_prepares(&self) {
        let now = now_millis();
        lock(&self.prepared.shards).retain(|_, p| p.until > now);
    }

    /// Takes the prepared entry of shard `shard` of `index_uuid` out, the
    /// prepare spent: its standby, when it had one and was not expired.
    pub(in crate::writer) fn take_prepared(&self, index_uuid: &str, shard: u32) -> Option<Standby> {
        let now = now_millis();
        // ALLOC: one key for the lookup.
        let taken = lock(&self.prepared.shards).remove(&(index_uuid.to_owned(), shard));
        taken.filter(|p| p.until > now).and_then(|p| p.standby)
    }

    /// Counts a handed-over shard's open: from its standby, or from the
    /// whole commit.
    pub(in crate::writer) fn note_transfer_open(&self, warm: bool) {
        let counter = if warm {
            &self.prepared.warm_opens
        } else {
            &self.prepared.cold_opens
        };
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// How many handed-over shards this role opened from a standby, and how
    /// many from their whole commit.
    pub fn transfer_opens(&self) -> (u64, u64) {
        (
            self.prepared.warm_opens.load(Ordering::Relaxed),
            self.prepared.cold_opens.load(Ordering::Relaxed),
        )
    }

    /// Keeps a prepared shard `millis` when no transfer follows, rather than
    /// [`PREPARED_MILLIS`]; for prepares made from now on.
    pub fn set_prepared_millis(&self, millis: u64) {
        self.prepared.kept_millis.store(millis, Ordering::Relaxed);
    }

    /// Charges standbys to `budget`'s open-indexes pool; until this is
    /// called a prepare restores none. Only the first call counts.
    pub fn set_standby_budget(&self, budget: &MemoryBudget) {
        let _ = self.prepared.budget.set(budget.clone());
    }
}
