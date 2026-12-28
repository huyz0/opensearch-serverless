//! Handing a busy shard back to the node placement now names, so a node that
//! joins takes its share of the shards already being written instead of
//! only the ones opened after it.
//!
//! Placement is rendezvous over the live writers, but a shard head, once
//! won, stays with its holder: after a join every write to a shard placement
//! moved goes to the joiner, which forwards it to the holder, for as long as
//! the holder lives. The pass, run after each lease refresh, lets go of a
//! few such shards that are being written: it publishes the shard, gives its
//! head back under the shard's quiet guard, and points its writes at the
//! new owner, which takes the head on the next write. A group that waited
//! on the guard is forwarded whole, since none of it was applied.
//! Membership is read from the leases the node already holds; no request is
//! made unless a shard moves.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use oss_cluster::placement::takes_shards;
use oss_format::NodeLease;
use oss_types::settings::{BoolSetting, Scope, Setting};

use oss_writer::bulk::{IndexInfo, Owner};

use super::{HandOver, Key, WriterRole, lock, now_millis};

mod drain;
mod place;
pub(super) use drain::DrainMoves;
mod warm;
use place::Placed;
use warm::Warm;

/// `serverless.placement.hand_back.enabled`: hand busy shards to the node
/// placement now names. Default false.
pub const HAND_BACK_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.placement.hand_back.enabled",
    false,
    Scope::Node,
    "Whether a writer lets go of a shard being written whose placement owner is now another \
     live writer (one that joined), so that node takes it on its next write instead of \
     forwarding every write to this one.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[HAND_BACK_ENABLED.setting()];

/// The most shards one pass hands back: a join moves a share of the fleet's
/// busy shards over several refreshes, not in one burst.
pub const PER_PASS: usize = 8;

/// How recently a shard must have been written to be handed back. An idle
/// shard costs nothing where it is, and moving it would cost a take.
pub const ACTIVE_MILLIS: u64 = 60_000;

/// How long a node remembers a shard it handed back, answering a write for
/// it as not its owner rather than taking it again: long enough for a
/// sender's remembered holder to be corrected by that answer.
pub const HANDED_KEEP_MILLIS: u64 = 30_000;

/// The least time a pass may spend moving shards: a twelfth of the settle
/// period, but never less than this.
pub const PASS_FLOOR_MILLIS: u64 = 50;

/// How many settle periods pass before shards opened since the last
/// membership change are placed again.
pub const RECHECK: i64 = 10;

/// The most handed-back shards remembered; a full memory drops the expired.
const HANDED_KEPT: usize = 4_096;

/// The longest a failed move waits before it is tried again, in settle
/// periods: a shard whose publish keeps racing its writes, or whose commit
/// stays staged, costs a publish at most this rarely.
pub const MAX_BACKOFF: u32 = 64;

/// The members first seen, by node id with the process seen then, at most
/// the fleet, and the shards lately handed back with the node they went to.
pub(super) struct HandBack {
    on: AtomicBool,
    /// How recently a shard must have been written to move.
    active_millis: AtomicU64,
    /// The least time a pass may spend moving shards.
    pass_floor_millis: AtomicU64,
    seen: Mutex<HashMap<String, (String, i64)>>,
    handed: Mutex<HashMap<Key, (String, u64)>>,
    moved: AtomicU64,
    /// The writer set the last placement saw and the held shards it places
    /// elsewhere: placement is hashed once a membership change, not once a
    /// refresh.
    last: Mutex<Last>,
}

/// What the last placement put elsewhere.
#[derive(Default)]
struct Last {
    digest: u64,
    /// The lease clock when it was worked out.
    at: Option<i64>,
    misplaced: Vec<Misplaced>,
    placed: Placed,
}

/// A held shard whose placement owner is another writer.
struct Misplaced {
    key: Key,
    name: String,
    to: String,
    /// Moves of it that failed in a row, and when the next may be tried.
    failures: u32,
    retry_at: i64,
}

/// How a move ended.
enum Moved {
    Done,
    /// The shard is no longer one to move here (gone, asleep, released).
    Gone,
    /// It stays, and is tried again after a back-off.
    Failed,
}

impl Default for HandBack {
    fn default() -> Self {
        Self {
            on: AtomicBool::new(false),
            active_millis: AtomicU64::new(ACTIVE_MILLIS),
            pass_floor_millis: AtomicU64::new(PASS_FLOOR_MILLIS),
            seen: Mutex::default(),
            handed: Mutex::default(),
            moved: AtomicU64::new(0),
            last: Mutex::default(),
        }
    }
}

/// A digest of the writers' node ids, order-free: placement reads only them.
fn digest(writers: &[&NodeLease]) -> u64 {
    use std::hash::{Hash, Hasher};
    writers.iter().fold(0u64, |acc, l| {
        let mut h = std::collections::hash_map::DefaultHasher::new();
        l.node_id.hash(&mut h);
        acc ^ h.finish()
    })
}

impl WriterRole {
    /// Whether busy shards are handed to the node placement names.
    pub fn set_hand_back(&self, on: bool) {
        self.hand_back.on.store(on, Ordering::Relaxed);
    }

    /// The least time one pass may spend moving shards, whatever the settle
    /// period; 50 ms (`PASS_FLOOR_MILLIS`) unless set.
    pub fn set_hand_back_pass_floor_millis(&self, millis: u64) {
        self.hand_back
            .pass_floor_millis
            .store(millis, Ordering::Relaxed);
    }

    /// How recently a shard must have been written to be handed back;
    /// [`ACTIVE_MILLIS`] unless set.
    pub fn set_hand_back_active_millis(&self, millis: u64) {
        self.hand_back
            .active_millis
            .store(millis, Ordering::Relaxed);
    }

    /// Shards handed back since the node started.
    pub fn handed_back(&self) -> u64 {
        self.hand_back.moved.load(Ordering::Relaxed)
    }

    /// Hands back, as the fleet's leases `members` say at `lease_now` (their
    /// clock), at most [`PER_PASS`] shards written in the last
    /// [`ACTIVE_MILLIS`] whose placement owner is another writer that has
    /// been a member for `settle_millis` and has room, stopping once the
    /// pass has run a twelfth of `settle_millis` (a quarter of a renewal).
    /// Answers how many moved. Nothing with the setting off or this node
    /// missing from `members`.
    pub fn hand_back(
        &self,
        members: &[NodeLease],
        lease_now: i64,
        settle_millis: i64,
        local: &str,
    ) -> usize {
        if !self.hand_back.on.load(Ordering::Relaxed) {
            return 0;
        }
        let started = std::time::Instant::now();
        // The routes' own view: unrevoked writers, whatever their stamp.
        // ALLOC: one entry a member, at most the fleet, once a refresh.
        let writers: Vec<&NodeLease> = members
            .iter()
            .filter(|l| !l.revoked && takes_shards(l))
            .collect();
        if !writers.iter().any(|l| l.node_id == local) {
            return 0;
        }
        let Some(opener) = &self.opener else {
            return 0;
        };
        let set = digest(&writers);
        // Placement is worked out again after a membership change, and every
        // RECHECK settle periods for shards that became busy or were opened
        // since; at most once a settle period. A shard placed before is
        // hashed over the joiners alone, the rest over every writer
        // (45.5 ms for 1,000 shards over 1,024 writers, release build).
        let misplaced = {
            let mut last = lock(&self.hand_back.last);
            let since = |n: i64| last.at.is_none_or(|at| lease_now.saturating_sub(at) >= n);
            let stale = since(settle_millis.saturating_mul(RECHECK));
            let due = since(settle_millis);
            if (last.digest != set || stale) && due {
                last.digest = set;
                last.at = Some(lease_now);
                let mut placed = std::mem::take(&mut last.placed);
                last.misplaced = self.misplaced(&writers, local, &mut placed);
                last.placed = placed;
            }
            if last.misplaced.is_empty() {
                return 0;
            }
            std::mem::take(&mut last.misplaced)
        };
        let settled = self.settled(&writers, lease_now, settle_millis, local);
        let budget = std::time::Duration::from_millis(
            u64::try_from(settle_millis / 12)
                .unwrap_or(0)
                .max(self.hand_back.pass_floor_millis.load(Ordering::Relaxed)),
        );
        let now = now_millis();
        let active_millis = self.hand_back.active_millis.load(Ordering::Relaxed);
        // ALLOC: one index a misplaced shard ready to move, once a pass.
        let mut wanted: Vec<(u64, usize)> = misplaced
            .iter()
            .enumerate()
            .filter(|(_, m)| m.retry_at <= lease_now)
            .filter(|(_, m)| settled.iter().any(|(l, _)| l.node_id == m.to))
            .filter_map(|(i, m)| {
                let slot = lock(&self.shards).get(&m.key).cloned()?;
                let s = lock(&slot);
                let active = !s.asleep()
                    && !s.released()
                    && !s.failed()
                    && now.saturating_sub(s.used_at()) <= active_millis;
                active.then(|| (s.used_at(), i))
            })
            .collect();
        // The most recently written first: they forward the most.
        wanted.sort_by_key(|w| std::cmp::Reverse(w.0));
        // ALLOC: one entry a target, at most the fleet, once a pass.
        let mut room: HashMap<&str, usize> = settled
            .iter()
            .map(|(l, r)| (l.node_id.as_str(), *r))
            .collect();
        let mut moved = 0usize;
        let mut misplaced = misplaced;
        // ALLOC: one flag a misplaced shard, once a pass.
        let mut drop_at = vec![false; misplaced.len()];
        for (_, i) in wanted.into_iter().take(PER_PASS) {
            if started.elapsed() >= budget {
                break;
            }
            let Some(m) = misplaced.get_mut(i) else {
                continue;
            };
            let Some(left) = room.get_mut(m.to.as_str()).filter(|r| **r > 0) else {
                continue;
            };
            match self.move_one(opener.as_ref(), &m.key, &m.name, &m.to) {
                Moved::Done => {
                    *left = left.saturating_sub(1);
                    moved = moved.saturating_add(1);
                    drop_at[i] = true;
                }
                Moved::Gone => drop_at[i] = true,
                Moved::Failed => {
                    m.failures = m.failures.saturating_add(1);
                    let periods = 1i64 << m.failures.min(MAX_BACKOFF.trailing_zeros());
                    m.retry_at = lease_now.saturating_add(settle_millis.saturating_mul(periods));
                }
            }
        }
        let mut flags = drop_at.into_iter();
        misplaced.retain(|_| !flags.next().unwrap_or(false));
        {
            let mut last = lock(&self.hand_back.last);
            if last.digest == set && last.misplaced.is_empty() {
                last.misplaced = misplaced;
            }
        }
        self.hand_back
            .moved
            .fetch_add(moved as u64, Ordering::Relaxed);
        moved
    }

    /// The writers first seen at least `settle_millis` before `lease_now`,
    /// unexpired, with the shards each may be given this pass: unbounded
    /// with no cap, else its free slots shared among the other writers
    /// that may send it some, and one from the first of them by id when
    /// that share rounds to none. Forgets the members gone.
    fn settled<'a>(
        &self,
        writers: &[&'a NodeLease],
        lease_now: i64,
        settle_millis: i64,
        local: &str,
    ) -> Vec<(&'a NodeLease, usize)> {
        let mut seen = lock(&self.hand_back.seen);
        // ALLOC: one borrowed id a writer, once a pass with work.
        let ids: std::collections::HashSet<&str> =
            writers.iter().map(|l| l.node_id.as_str()).collect();
        seen.retain(|node, _| ids.contains(node.as_str()));
        let senders = writers.len().saturating_sub(1).max(1);
        writers
            .iter()
            .copied()
            .filter_map(|l| {
                let first = match seen.get_mut(&l.node_id) {
                    Some((process, first)) if *process == l.ephemeral_id => *first,
                    Some(entry) => {
                        // ALLOC: one id a member that restarted.
                        *entry = (l.ephemeral_id.clone(), lease_now);
                        lease_now
                    }
                    None => {
                        // ALLOC: one entry a member, at most the fleet.
                        seen.insert(l.node_id.clone(), (l.ephemeral_id.clone(), lease_now));
                        lease_now
                    }
                };
                if lease_now.saturating_sub(first) < settle_millis || l.is_expired_at(lease_now) {
                    return None;
                }
                if l.cap <= 0 || l.held < 0 {
                    return Some((l, usize::MAX));
                }
                let free = usize::try_from(l.cap.saturating_sub(l.held)).unwrap_or(0);
                let share = free.checked_div(senders).unwrap_or(0);
                let first_sender = writers
                    .iter()
                    .map(|w| w.node_id.as_str())
                    .filter(|id| *id != l.node_id)
                    .min();
                let room = if share == 0 && free > 0 && first_sender == Some(local) {
                    1
                } else {
                    share
                };
                (room > 0).then_some((l, room))
            })
            .collect()
    }

    /// Publishes the shard and hands its head to `to` (or, when `to` did not
    /// prepare it, gives it back) under one quiesce, then points its writes
    /// at `to`. A prepare refused or failed leaves the shard here this pass.
    /// A head that may not have gone leaves the shard asleep, so its next
    /// write reads the head again.
    fn move_one(&self, opener: &dyn super::ShardOpener, key: &Key, name: &str, to: &str) -> Moved {
        let Some(slot) = lock(&self.shards).get(key).cloned() else {
            return Moved::Gone;
        };
        if self.splits.is_moving(&key.0, key.1) {
            waits(key, to, "it is splitting", "");
            return Moved::Failed;
        }
        // Before the pause: publish what the shard owes and have the new
        // owner restore it.
        let warm = self.warm_prepare((key, name), to, &slot);
        if matches!(warm, Warm::Skip) {
            return Moved::Failed;
        }
        // The head is read before the pause, so the pause is its swap
        // alone: only this node writes the head while it holds it.
        let read = match &warm {
            Warm::Ready(_) => {
                let term = lock(&slot).term();
                opener.hand_over_read((name, &key.0, key.1), term, to)
            }
            Warm::Cold | Warm::Skip => None,
        };
        // Held across the publish and the hand-over: no group stages between
        // them, so a busy shard is not left owing a commit at the check.
        let pipe = lock(&slot).pipeline();
        let _held_back = pipe.quiesce();
        if let Some(publishing) = &self.publishing
            && let Err(e) = self.publish_owed(publishing, (key, name), &slot)
        {
            waits(
                key,
                to,
                "its publish under the quiesce failed",
                &format!("{e:?}"),
            );
            return Moved::Failed;
        }
        // Held from here to the release: a publish that took its snapshot
        // first lands before the head moves, and one after finds the slot
        // released, so this node writes no commit after its hand-over.
        let gate = self.publishing.as_ref().map(|p| p.gate(key, name));
        let (mut held, quiet) = super::pipelined::quiet_slot(&slot);
        if held.asleep() || held.released() || held.failed() {
            return Moved::Gone;
        }
        if self
            .publishing
            .as_ref()
            // QUIESCED: `quiet_slot` above holds the shard's groups back.
            .is_some_and(|p| p.unpublished(key, held.max_seq_no()))
        {
            waits(
                key,
                to,
                "writes are still unpublished after the quiesce",
                "",
            );
            return Moved::Failed;
        }
        // The head goes first, under the slot's lock: no group of the shard
        // runs until the slot says where its writes go.
        let term = held.term();
        let handed = match (&warm, read) {
            // The swap is conditional on the head as read: one written since
            // is not swapped.
            (Warm::Ready(ephemeral), Some(read)) => opener.hand_over(read, (to, ephemeral)),
            _ => HandOver::Cannot,
        };
        // A head that cannot be handed over is given back, as before.
        let head = match handed {
            HandOver::Done(head) => Some(Some(head)),
            HandOver::Unknown => None,
            HandOver::Cannot => opener.give_back(name, &key.0, key.1, term).then_some(None),
        };
        let Some(head) = head else {
            // The release may have landed before its answer was lost: sleep
            // the shard, as a hand-off does, so its next write wakes it by
            // reading the head.
            held.sleep();
            drop(held);
            self.remember_asleep(key, term, now_millis());
            self.release(&key.0, key.1, &slot);
            return Moved::Gone;
        };
        // Read before the release forgets the shard's publisher.
        let generation = self
            .publishing
            .as_ref()
            .and_then(|p| p.last_generation(key))
            .and_then(|g| i64::try_from(g).ok())
            .unwrap_or(-1);
        // ALLOC: one id a shard handed back.
        held.move_to(to.to_owned());
        drop(held);
        self.remember_handed(key, to);
        self.release(&key.0, key.1, &slot);
        // Released: a publish now finds the slot let go. The gate, node-wide
        // without packs, is not held across the call below.
        drop(gate);
        // Told while the shard's writes are still held back.
        self.tell_handed((key, name), to, head, generation);
        drop(quiet);
        Moved::Done
    }

    fn remember_handed(&self, key: &Key, to: &str) {
        let now = now_millis();
        let mut handed = lock(&self.hand_back.handed);
        if handed.len() >= HANDED_KEPT {
            handed.retain(|_, (_, until)| *until > now);
        }
        if handed.len() < HANDED_KEPT {
            // ALLOC: one entry a shard handed back, bounded by HANDED_KEPT.
            handed.insert(
                key.clone(),
                (to.to_owned(), now.saturating_add(HANDED_KEEP_MILLIS)),
            );
        }
    }

    /// The node a shard not held here was lately handed back to. A group
    /// for it is answered as not this node's, never opened here again, so
    /// a sender that remembered this node as its holder asks the new one.
    /// Nothing once placement names this node again (the new owner left).
    pub(super) fn handed_to(&self, index: &IndexInfo, shard: u32) -> Option<String> {
        let now = now_millis();
        let mut handed = lock(&self.hand_back.handed);
        if handed.is_empty() {
            return None;
        }
        // ALLOC: one key a lookup, only once something was handed back.
        let key = (index.uuid.clone(), shard);
        let to = match handed.get(&key) {
            Some((to, until)) if *until > now => to.clone(),
            Some(_) => {
                handed.remove(&key);
                return None;
            }
            None => return None,
        };
        drop(handed);
        if matches!(self.routes.owner(index, shard), Owner::Local) {
            lock(&self.hand_back.handed).remove(&key);
            return None;
        }
        Some(to)
    }
}

/// Logs why the shard `key` stays on this node this pass instead of moving
/// to `to`: it is tried again after a back-off that doubles each time, so a
/// join that never takes its share says why. At most [`PER_PASS`] lines a
/// refresh.
fn waits(key: &Key, to: &str, why: &str, detail: &str) {
    oss_obs::info!(
        "a busy shard stays for now",
        index_uuid = key.0.as_str(),
        shard = key.1,
        to = to,
        why = why,
        detail = detail
    );
}
