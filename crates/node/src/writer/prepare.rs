//! The new owner's side of a warm move: a writer about to hand a busy shard
//! to this node asks it to prepare the shard first, and this node remembers
//! the term and commit generation it was asked for, a while.
//! Docs: docs/specs/placement-warm-move.

use std::collections::HashMap;
use std::sync::Mutex;

use super::{Key, WriterRole, lock, now_millis};

/// How long a prepared shard is remembered when no transfer follows.
pub const PREPARED_MILLIS: u64 = 30_000;

/// The most shards remembered as prepared at once.
pub const PREPARED_KEPT: usize = 256;

/// The shards this node was asked to prepare.
#[derive(Default)]
pub(super) struct Prepared {
    shards: Mutex<HashMap<Key, Prep>>,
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
    /// takes heads, the shard held here already, or too many prepared).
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
        if self.held(index_uuid, shard) {
            return Err("the shard is held here already".to_owned());
        }
        let now = now_millis();
        let mut shards = lock(&self.prepared.shards);
        if shards.len() >= PREPARED_KEPT {
            shards.retain(|_, p| p.until > now);
        }
        // ALLOC: one entry a shard prepared, bounded by PREPARED_KEPT.
        let key: Key = (index_uuid.to_owned(), shard);
        if shards.len() >= PREPARED_KEPT && !shards.contains_key(&key) {
            return Err("too many shards are being prepared here".to_owned());
        }
        shards.insert(
            key,
            Prep {
                term,
                generation,
                until: now.saturating_add(PREPARED_MILLIS),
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
}
