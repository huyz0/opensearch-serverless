//! The new owner's side of a warm move: a writer about to hand a busy shard
//! to this node asks it to prepare the shard first, and this node remembers
//! the term and commit generation it was asked for, a while.
//! Docs: docs/specs/placement-warm-move.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{Key, WriterRole, lock, now_millis};

/// How long a prepared shard is remembered when no transfer follows.
pub const PREPARED_MILLIS: u64 = 30_000;

/// The most shards remembered as prepared at once.
pub const PREPARED_KEPT: usize = 256;

/// The longest index uuid a prepare may name, in bytes; uuids are 22.
pub const PREPARED_UUID_BYTES: usize = 64;

/// The shards this node was asked to prepare.
pub(super) struct Prepared {
    shards: Mutex<HashMap<Key, Prep>>,
    /// How long an entry is kept, in milliseconds.
    kept_millis: AtomicU64,
}

impl Default for Prepared {
    fn default() -> Self {
        Self {
            shards: Mutex::default(),
            kept_millis: AtomicU64::new(PREPARED_MILLIS),
        }
    }
}

/// What a prepare named, and until when it is kept.
#[derive(Clone, Copy)]
struct Prep {
    term: i64,
    generation: i64,
    until: u64,
}

impl WriterRole {
    /// Prepares shard `shard` of incarnation `index_uuid`, held elsewhere at
    /// `term` with its commit at `generation`, for a hand-over to this node:
    /// answers this process's ephemeral id, or why not (no opener that
    /// takes heads, the shard held here already, a uuid too long, a newer
    /// term prepared, or too many prepared). The shard may be taken here
    /// between the check and the entry; what adopts a prepared shard reads
    /// its head, so such an entry is only ever unused.
    ///
    /// # Errors
    ///
    /// Why this node will not prepare the shard.
    pub fn prepare(
        &self,
        index_uuid: &str,
        shard: u32,
        term: i64,
        generation: i64,
    ) -> Result<String, String> {
        let Some(ephemeral) = self.opener.as_ref().and_then(|o| o.ephemeral_id()) else {
            return Err("this node takes no shard heads".to_owned());
        };
        if index_uuid.len() > PREPARED_UUID_BYTES {
            return Err("the index uuid is too long".to_owned());
        }
        if self.held(index_uuid, shard) {
            return Err("the shard is held here already".to_owned());
        }
        let now = now_millis();
        let kept = self.prepared.kept_millis.load(Ordering::Relaxed);
        let mut shards = lock(&self.prepared.shards);
        if shards.len() >= PREPARED_KEPT {
            shards.retain(|_, p| p.until > now);
        }
        // ALLOC: one entry a shard prepared, bounded by PREPARED_KEPT keys of
        // at most PREPARED_UUID_BYTES.
        let key: Key = (index_uuid.to_owned(), shard);
        match shards.get(&key) {
            Some(p) if p.until > now && p.term > term => {
                return Err("the shard is prepared at a newer term".to_owned());
            }
            Some(_) => {}
            None if shards.len() >= PREPARED_KEPT => {
                return Err("too many shards are being prepared here".to_owned());
            }
            None => {}
        }
        shards.insert(
            key,
            Prep {
                term,
                generation,
                until: now.saturating_add(kept),
            },
        );
        // ALLOC: the id, once an answer.
        Ok(ephemeral.to_owned())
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

    /// Keeps a prepared shard `millis` when no transfer follows, rather than
    /// [`PREPARED_MILLIS`]; for prepares made from now on.
    pub fn set_prepared_millis(&self, millis: u64) {
        self.prepared.kept_millis.store(millis, Ordering::Relaxed);
    }
}
