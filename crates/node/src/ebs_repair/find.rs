//! How the repair finds lost processes: dead leases the view lists, and
//! nodes that left the view without one.

use std::collections::HashSet;

use oss_cluster::lease::DeadLease;
use oss_format::{NodeLease, PendingRepair};

use super::{RepairStats, State, failed, gone, winner};

impl super::Repair {
    /// The nodes that left the view since the last tick with no dead lease
    /// in it (a view taken from a peer names only dead leases with write-log
    /// epochs, and a clean leave deletes its lease), and those whose last
    /// try failed: of those this node coordinates, one lease read each. A
    /// lease run out whose process still owns the record, or a lease gone
    /// (or a prune marker) with a record owner, is an entry to add.
    pub(super) fn departed(
        &self,
        state: &mut State,
        stats: &mut RepairStats,
        (live, ids): (&[NodeLease], &HashSet<String>),
        dead: &[DeadLease],
        now: i64,
    ) -> Vec<PendingRepair> {
        // ALLOC: none until a node leaves.
        let mut adds = Vec::new();
        let mine = |id: &String| {
            !ids.contains(id)
                && !dead.iter().any(|d| &d.node_id == id)
                && winner(id, live, now) == Some(self.self_id.as_str())
        };
        // ALLOC: the ids that left or wait for a retry, at most max_members.
        let left: Vec<String> = state
            .live
            .iter()
            .chain(state.retry.iter())
            .filter(|id| mine(id))
            .cloned()
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        // A retry another path now handles (live again, listed dead, or
        // another winner) is dropped.
        state.retry.retain(|id| mine(id));
        for id in left {
            let lost = match self.seams.fleet.lease(&id) {
                // Live: the view lags, and a later refresh has it.
                Ok(Some(lease)) if !gone(&lease, now) => None,
                Ok(Some(lease)) if !lease.ephemeral_id.is_empty() => {
                    Some(Some((lease.ephemeral_id, lease.expires_at_millis.min(now))))
                }
                // Gone, or a prune marker: whoever owns the record is lost.
                Ok(_) => Some(None),
                Err(e) => {
                    state.retry.insert(id);
                    failed(state, stats, "reading a lease", &e);
                    continue;
                }
            };
            let Some(lost) = lost else {
                state.retry.remove(&id);
                continue;
            };
            match self.seams.records.owner(&id) {
                Ok(owner) => {
                    stats.probed = stats.probed.saturating_add(1);
                    state.retry.remove(&id);
                    let entry = match (owner, lost) {
                        (Some(owner), None) => Some((owner, now)),
                        (Some(owner), Some((eph, since))) if owner == eph => Some((owner, since)),
                        _ => None,
                    };
                    if let Some((ephemeral_id, dead_since)) = entry {
                        adds.push(PendingRepair {
                            node_id: id,
                            ephemeral_id,
                            dead_since,
                        });
                    }
                }
                Err(e) => {
                    state.retry.insert(id);
                    failed(state, stats, "reading a record's owner", &e);
                }
            }
        }
        adds
    }

    /// Each lost process in `dead` that this node coordinates, its record's
    /// owner read once: still the lost process, an entry to add.
    pub(super) fn probe(
        &self,
        state: &mut State,
        stats: &mut RepairStats,
        live: &[NodeLease],
        dead: &[DeadLease],
        now: i64,
    ) -> Vec<PendingRepair> {
        // ALLOC: none until a process is lost.
        let mut adds = Vec::new();
        for lost in dead.iter().filter(|d| !d.ephemeral_id.is_empty()) {
            // ALLOC: one key a lost process, at most max_members.
            let key = (lost.node_id.clone(), lost.ephemeral_id.clone());
            if state.seen.insert(key.clone()) {
                state.stale = true;
            }
            if state.probed.contains(&key) {
                continue;
            }
            if live
                .iter()
                .any(|l| l.node_id == lost.node_id && !gone(l, now))
            {
                // Restarted: the new process claims and reconciles the record.
                state.probed.insert(key);
                continue;
            }
            if winner(&lost.node_id, live, now) != Some(self.self_id.as_str()) {
                continue;
            }
            match self.seams.records.owner(&lost.node_id) {
                Ok(owner) => {
                    stats.probed = stats.probed.saturating_add(1);
                    if owner.as_deref() == Some(lost.ephemeral_id.as_str()) {
                        adds.push(PendingRepair {
                            node_id: key.0.clone(),
                            ephemeral_id: key.1.clone(),
                            // A revoked lease keeps its stamp, maybe ahead.
                            dead_since: lost.expires_at_millis.min(now),
                        });
                    }
                    state.probed.insert(key);
                }
                Err(e) => failed(state, stats, "reading a record's owner", &e),
            }
        }
        // Forget the processes no longer listed (pruned leases; one a
        // refresh could not read costs a probe again when it is back).
        let listed = |(node, eph): &(String, String)| {
            dead.iter()
                .any(|d| &d.node_id == node && &d.ephemeral_id == eph)
        };
        state.seen.retain(listed);
        state.probed.retain(listed);
        adds
    }
}
