//! A draining node hands on the shards on node disks it writes
//! (docs/specs/ebs-accept EA-v-d): its drain keeps their sets until another
//! writer has them, and nothing else moves them, since placement no longer
//! names a draining node and an idle shard is never handed back.
//!
//! Each pass, after a refresh, moves at most [`PER_PASS`] of them, busy or
//! idle, to the writer placement names among the members that take shards
//! (never a draining one), the same warm way a hand-back moves a shard: the
//! owed commit published (holders alone count while draining), the new
//! owner asked to prepare it (it keeps the commit from holders, this node
//! first), the head handed over. An asleep shard's head is given back, so
//! its next write opens it where placement says, not here. A shard that
//! does not move waits a back-off doubling up to [`MAX_BACKOFF`] refreshes;
//! a pass stops at its time budget. No request unless a shard moves.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_cluster::placement::{ShardKey, owner, takes_shards};
use oss_format::NodeLease;
use oss_writer::publish::CopyGate as _;

use super::super::{Key, ShardSlot, WriterRole, lock};
use super::{MAX_BACKOFF, Moved, PASS_FLOOR_MILLIS, PER_PASS};

/// The shards a draining node failed to move, with the failures in a row
/// and the lease time the next try waits for.
#[derive(Default)]
pub(in crate::writer) struct DrainMoves(Mutex<HashMap<Key, (u32, i64)>>);

impl WriterRole {
    /// Whether this node writes shard `shard` of index `uuid` now: it holds
    /// the shard, awake or asleep (an asleep shard wakes on its next write;
    /// a drain gives its head back first).
    #[must_use]
    pub fn writes_now(&self, uuid: &str, shard: u32) -> bool {
        self.slot(uuid, shard)
            .is_some_and(|slot| !lock(&slot).released())
    }

    /// When `local`'s own lease in `members` says it drains, moves at most
    /// eight shards on node disks it writes, due at `lease_now`, to the
    /// writer placement names among the members that take shards, and
    /// stops once the pass has run a twelfth of `settle_millis` (at least
    /// 50 ms). Answers how many moved; nothing when not
    /// draining, with no other writer, or before the copy gates are set.
    pub fn hand_over_draining(
        &self,
        members: &[NodeLease],
        lease_now: i64,
        settle_millis: i64,
        local: &str,
    ) -> usize {
        if !members
            .iter()
            .any(|l| l.node_id == local && l.drain.is_some())
        {
            return 0;
        }
        let (Some(opener), Some(publishing)) = (&self.opener, &self.publishing) else {
            return 0;
        };
        let Some(gates) = publishing.copy_gates() else {
            return 0;
        };
        let started = Instant::now();
        let budget = Duration::from_millis(
            u64::try_from(settle_millis / 12)
                .unwrap_or(0)
                .max(PASS_FLOOR_MILLIS),
        );
        // ALLOC: one id a writer, at most the fleet, once a pass while draining.
        let ids: Vec<&str> = members
            .iter()
            .filter(|l| {
                l.node_id != local && !l.revoked && !l.is_expired_at(lease_now) && takes_shards(l)
            })
            .map(|l| l.node_id.as_str())
            .collect();
        if ids.is_empty() {
            return 0;
        }
        // The handles first, so no slot lock is waited on under the map's.
        // ALLOC: one handle a held shard, once a pass while draining.
        let slots: Vec<(Key, Arc<Mutex<ShardSlot>>)> = lock(&self.shards)
            .iter()
            .map(|(k, slot)| (k.clone(), Arc::clone(slot)))
            .collect();
        let (mut tried, mut moved) = (0usize, 0usize);
        for (key, slot) in slots {
            if tried == PER_PASS || started.elapsed() >= budget {
                break;
            }
            let due = lock(&self.drain_moves.0)
                .get(&key)
                .is_none_or(|(_, at)| *at <= lease_now);
            let Some(name) = self.names.name_of(&key.0).filter(|_| due) else {
                continue;
            };
            // Told by the shard's open, whatever the index cache says.
            if !publishing.gate_for(gates, &name, &key).keeps_own() {
                continue;
            }
            let (asleep, gone, term) = {
                let s = lock(&slot);
                (s.asleep(), s.released() || s.failed(), s.term())
            };
            if gone {
                continue;
            }
            tried = tried.saturating_add(1);
            let done = if asleep {
                self.give_back_asleep(opener.as_ref(), (&key, &name), &slot, term)
            } else {
                let shard = ShardKey::new(&name, i32::try_from(key.1).unwrap_or(i32::MAX));
                owner(shard, ids.iter().copied()).is_some_and(|to| {
                    !matches!(
                        self.move_one(opener.as_ref(), &key, &name, to),
                        Moved::Failed
                    )
                })
            };
            self.note_drain_move(&key, done, (lease_now, settle_millis));
            moved = moved.saturating_add(usize::from(done));
        }
        self.hand_back
            .moved
            .fetch_add(moved as u64, std::sync::atomic::Ordering::Relaxed);
        moved
    }

    /// Gives back the head of an asleep shard at `term` and lets its slot
    /// go: whether it is no longer this node's.
    fn give_back_asleep(
        &self,
        opener: &dyn super::super::ShardOpener,
        (key, name): (&Key, &str),
        slot: &Arc<Mutex<ShardSlot>>,
        term: i64,
    ) -> bool {
        let held = lock(slot);
        // Woken since: moved warm at a later pass.
        if !held.asleep() || !opener.give_back(name, &key.0, key.1, term) {
            return false;
        }
        drop(held);
        self.release(&key.0, key.1, slot);
        true
    }

    /// Forgets `key` once it moved; else backs it off, a settle period
    /// doubled for each failure in a row.
    fn note_drain_move(&self, key: &Key, done: bool, (lease_now, settle_millis): (i64, i64)) {
        let mut moves = lock(&self.drain_moves.0);
        if done {
            moves.remove(key);
            return;
        }
        let failures = moves.get(key).map_or(0, |(n, _)| *n).saturating_add(1);
        let periods = 1i64 << failures.min(MAX_BACKOFF.trailing_zeros());
        let at = lease_now.saturating_add(settle_millis.saturating_mul(periods));
        // ALLOC: one entry a shard held here that failed to move, at most the
        // shards held.
        moves.insert(key.clone(), (failures, at));
    }
}
