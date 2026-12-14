//! How the repair adds the entries it found and ends the ones it
//! coordinates.

use oss_cluster::holdings::pending::Added;
use oss_format::{MAX_PENDING, NodeLease, PendingRepair};

use super::walking::Walked;
use super::{RepairStats, State, count, failed, gone, winner};

/// The wait after a first failed lease read or clear of an entry,
/// milliseconds; it doubles to [`MOST_BACKOFF`].
const FIRST_BACKOFF: i64 = 10_000;

/// The longest wait between tries of one entry.
const MOST_BACKOFF: i64 = 600_000;

/// How an entry ended.
enum Ended {
    /// A live process holds the node's id, or owns its record.
    Revived,
    /// The record was cleared.
    Cleared,
}

impl super::Repair {
    /// Adds `adds` to the register, and the entries waiting for room once
    /// it was seen with some.
    pub(super) fn add(
        &self,
        state: &mut State,
        stats: &mut RepairStats,
        adds: Vec<PendingRepair>,
        live: &[NodeLease],
        now: i64,
    ) {
        // A waiting entry whose node is live again, or that another node
        // now coordinates, is dropped.
        state.waiting_room.retain(|w| {
            !live.iter().any(|l| l.node_id == w.node_id && !gone(l, now))
                && winner(&w.node_id, live, now) == Some(self.self_id.as_str())
        });
        let retry = if state.room {
            std::mem::take(&mut state.waiting_room)
        } else {
            // ALLOC: none.
            Vec::new()
        };
        for entry in adds.into_iter().chain(retry) {
            match self.seams.records.add(&entry) {
                // Present: this node's swap applied with its answer lost,
                // or a node with another view added it first.
                Ok(added @ (Added::Added | Added::Present)) => {
                    if matches!(added, Added::Added) {
                        stats.added = stats.added.saturating_add(1);
                    }
                    if !state.pending.contains(&entry) {
                        state.pending.retain(|p| p.node_id != entry.node_id);
                        state.pending.push(entry);
                    }
                }
                Ok(Added::Full) => {
                    state.room = false;
                    if state.waiting_room.len() < MAX_PENDING
                        && !state.waiting_room.contains(&entry)
                    {
                        state.waiting_room.push(entry);
                    }
                }
                Err(e) => {
                    // Found again at a later tick.
                    state
                        .probed
                        .remove(&(entry.node_id.clone(), entry.ephemeral_id.clone()));
                    state.retry.insert(entry.node_id);
                    failed(state, stats, "adding a pending repair", &e);
                }
            }
        }
    }

    /// Ends each entry this node coordinates whose grace has passed.
    pub(super) fn repair(
        &self,
        state: &mut State,
        stats: &mut RepairStats,
        live: &[NodeLease],
        now: i64,
    ) {
        let grace = (self.seams.grace)().max(0);
        Self::reap(state);
        // With indices on node disks possible, a record is walked whatever
        // the repair setting: their lines have no other copy.
        let walk = self.walk.as_ref().filter(|w| {
            let settings = (w.settings)();
            settings.on || settings.ebs
        });
        let (mut coordinated, mut waiting) = (0usize, 0usize);
        // ALLOC: the entries, at most MAX_PENDING.
        let entries = state.pending.clone();
        for entry in entries {
            if winner(&entry.node_id, live, now) != Some(self.self_id.as_str()) {
                // Another node walks it: what this one's walks found of its
                // lines goes from this node's lease (docs/specs/ebs-health).
                for ((n, e), memo) in &mut state.memos {
                    if *n == entry.node_id && *e == entry.ephemeral_id {
                        memo.ebs = super::lines::EbsLines::default();
                    }
                }
                continue;
            }
            coordinated = coordinated.saturating_add(1);
            // ALLOC: one key an entry ended or retried, at most MAX_PENDING.
            let key = (entry.node_id.clone(), entry.ephemeral_id.clone());
            if !state.ended.contains(&key) {
                if state.backoff.get(&key).is_some_and(|(at, _)| now < *at) {
                    waiting = waiting.saturating_add(1);
                    continue;
                }
                let in_view = live
                    .iter()
                    .any(|l| l.node_id == entry.node_id && !gone(l, now));
                let ended = if in_view {
                    // A process holds the id again (a restart, or the lost
                    // one back from a pause): no request.
                    Some(Ended::Revived)
                } else if now < entry.dead_since.saturating_add(grace) {
                    waiting = waiting.saturating_add(1);
                    continue;
                } else if let Some(walk) = walk {
                    match self.walk_entry(walk, (state, stats), &entry, grace) {
                        Walked::Running => {
                            waiting = waiting.saturating_add(1);
                            continue;
                        }
                        Walked::Again => None,
                        Walked::Revived => Some(Ended::Revived),
                        Walked::Cleared => Some(Ended::Cleared),
                    }
                } else {
                    self.end(state, stats, &entry, now)
                };
                let Some(ended) = ended else {
                    let wait = state.backoff.get(&key).map_or(FIRST_BACKOFF, |(_, w)| *w);
                    // ALLOC: as above.
                    state.backoff.insert(
                        key,
                        (
                            now.saturating_add(wait),
                            wait.saturating_mul(2).min(MOST_BACKOFF),
                        ),
                    );
                    continue;
                };
                match ended {
                    Ended::Revived => stats.revived = stats.revived.saturating_add(1),
                    Ended::Cleared => stats.cleared = stats.cleared.saturating_add(1),
                }
                state.backoff.remove(&key);
                state.memos.remove(&key);
                // ALLOC: as above.
                state.ended.insert(key.clone());
            }
            match self
                .seams
                .records
                .remove(&entry.node_id, &entry.ephemeral_id)
            {
                Ok(()) => {
                    state.pending.retain(|p| p != &entry);
                    state.ended.remove(&key);
                    state.room = true;
                }
                Err(e) => failed(state, stats, "removing a pending repair", &e),
            }
        }
        // Only entries still pending keep their marks.
        let pending = &state.pending;
        let listed = |(node, eph): &(String, String)| {
            pending
                .iter()
                .any(|p| &p.node_id == node && &p.ephemeral_id == eph)
        };
        state.ended.retain(listed);
        state.backoff.retain(|key, _| listed(key));
        state.reports.retain(|key, _| listed(key));
        state.memos.retain(|key, _| listed(key));
        stats.coordinated = coordinated;
        stats.waiting = waiting;
    }

    /// Reads the node's lease once and, with no live process holding it,
    /// clears the record; `None` when a request failed.
    fn end(
        &self,
        state: &mut State,
        stats: &mut RepairStats,
        entry: &PendingRepair,
        now: i64,
    ) -> Option<Ended> {
        let lease = match self.seams.fleet.lease(&entry.node_id) {
            Ok(lease) => lease,
            Err(e) => {
                failed(state, stats, "reading a lease", &e);
                return None;
            }
        };
        if lease.is_some_and(|l| !gone(&l, now)) {
            return Some(Ended::Revived);
        }
        match self
            .seams
            .records
            .clear(&entry.node_id, &entry.ephemeral_id)
        {
            Ok(cleared) if cleared.live => Some(Ended::Revived),
            Ok(cleared) => {
                stats.chunks_deleted = stats.chunks_deleted.saturating_add(count(cleared.deleted));
                stats.chunks_kept = stats.chunks_kept.saturating_add(count(cleared.kept));
                Some(Ended::Cleared)
            }
            Err(e) => {
                failed(state, stats, "clearing a record", &e);
                None
            }
        }
    }
}
