//! How the tick runs walks (docs/specs/ebs-repair-walk): one walk thread
//! at a time; each entry remembers the chunks its last clear kept and its
//! indices' graces and modes, so a retry reads only those chunks and no
//! index twice.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::thread::JoinHandle;

use oss_format::PendingRepair;

use super::lines::EbsLines;
use super::walk::{Report, Walk, WalkEnd, WalkStats, run};
use super::{RepairStats, State, count, failed};

/// The walk running, and the entry it walks.
pub(super) type Job = ((String, String), JoinHandle<Report>);

/// What an entry carries from one walk to the next.
#[derive(Debug, Default)]
pub(super) struct Memo {
    /// The chunks the last clear kept; `None`: read every chunk.
    pub(super) kept: Option<Vec<usize>>,
    /// Index graces known, milliseconds, and whether each index is on
    /// node disks.
    pub(super) graces: HashMap<String, (u64, bool)>,
    /// Shards repaired by earlier walks.
    pub(super) repaired: HashSet<String>,
    /// The lines of indices on node disks the last whole walk left waiting.
    pub(super) ebs: EbsLines,
}

/// Where an entry's walk stands after a tick.
pub(super) enum Walked {
    /// A walk runs (this entry's, or another waits its turn).
    Running,
    /// Not ended: tried again after a backoff.
    Again,
    /// Revived.
    Revived,
    /// Cleared, every chunk gone.
    Cleared,
}

impl super::Repair {
    /// Takes the report of a walk that ended.
    pub(super) fn reap(state: &mut State) {
        if state.job.as_ref().is_some_and(|(_, h)| h.is_finished())
            && let Some((key, handle)) = state.job.take()
        {
            let report = handle.join().unwrap_or_else(|_| Report {
                end: WalkEnd::Failed("the walk thread panicked".to_owned()),
                graces: HashMap::new(),
                repaired: HashSet::new(),
                stats: WalkStats::default(),
                ebs: super::lines::EbsLines::default(),
            });
            // ALLOC: one report an entry walked, at most MAX_PENDING.
            state.reports.insert(key, report);
        }
    }

    /// Walks `entry` past its cluster `grace`, or takes its last walk's end.
    pub(super) fn walk_entry(
        &self,
        walk: &Arc<Walk>,
        (state, stats): (&mut State, &mut RepairStats),
        entry: &PendingRepair,
        grace: i64,
    ) -> Walked {
        // ALLOC: one key a walk, at most MAX_PENDING.
        let key = (entry.node_id.clone(), entry.ephemeral_id.clone());
        if state.job.as_ref().is_some_and(|(k, _)| *k == key) {
            return Walked::Running;
        }
        if let Some(report) = state.reports.remove(&key) {
            return Self::settle(state, stats, key, report);
        }
        // A relost pass drives the same gates: the walk starts after it.
        if state.job.is_some() || state.relosting {
            return Walked::Running;
        }
        let memo = state.memos.remove(&key).unwrap_or_default();
        let (walk, self_id, entry_owned) = (
            Arc::clone(walk),
            self.self_id.clone(),
            // ALLOC: one entry a walk.
            entry.clone(),
        );
        let kept = memo.kept.clone();
        // ALLOC: the entry's graces and repaired keys, once a walk.
        let known = (memo.graces.clone(), memo.repaired.clone());
        state.memos.insert(key.clone(), memo);
        match std::thread::Builder::new()
            .name("ebs-repair-walk".to_owned())
            .spawn(move || {
                run(
                    &walk,
                    &self_id,
                    (&entry_owned, grace),
                    kept.as_deref(),
                    known,
                )
            }) {
            Ok(handle) => {
                state.job = Some((key, handle));
                Walked::Running
            }
            Err(e) => {
                failed(state, stats, "starting a repair walk", &e.to_string());
                Walked::Again
            }
        }
    }

    /// Takes `report` for the entry at `key`.
    fn settle(
        state: &mut State,
        stats: &mut RepairStats,
        key: (String, String),
        report: Report,
    ) -> Walked {
        let walked = stats.walk.get_or_insert_with(WalkStats::default);
        add(walked, &report.stats);
        let memo = state.memos.entry(key).or_default();
        memo.graces = report.graces;
        memo.repaired = report.repaired;
        memo.ebs = match &report.end {
            // A walk cut short: what the last whole one found stands.
            WalkEnd::Failed(_) => std::mem::take(&mut memo.ebs),
            WalkEnd::Cleared(_, kept) if !kept.is_empty() => report.ebs.after(&memo.ebs),
            // Ended, or another node coordinates it now: names nothing.
            _ => EbsLines::default(),
        };
        match report.end {
            WalkEnd::Revived => Walked::Revived,
            WalkEnd::NotWinner => Walked::Again,
            WalkEnd::Cleared(cleared, kept) => {
                stats.chunks_deleted = stats.chunks_deleted.saturating_add(count(cleared.deleted));
                stats.chunks_kept = stats.chunks_kept.saturating_add(count(cleared.kept));
                if kept.is_empty() {
                    Walked::Cleared
                } else {
                    memo.kept = Some(kept);
                    Walked::Again
                }
            }
            WalkEnd::Failed(e) => {
                failed(state, stats, "a repair walk", &e);
                Walked::Again
            }
        }
    }
}

/// Adds one walk's `stats` to the totals; the last walk's gauges replace.
fn add(total: &mut WalkStats, one: &WalkStats) {
    total.walks = total.walks.saturating_add(one.walks);
    total.copied = total.copied.saturating_add(one.copied);
    total.gone = total.gone.saturating_add(one.gone);
    total.gave_up = total.gave_up.saturating_add(one.gave_up);
    total.unnamed = total.unnamed.saturating_add(one.unnamed);
    total.hybrid_cleared = total.hybrid_cleared.saturating_add(one.hybrid_cleared);
    total.graces_read = total.graces_read.saturating_add(one.graces_read);
    total.in_grace = one.in_grace;
    total.ebs_waiting = one.ebs_waiting;
    total.ebs_indices.clone_from(&one.ebs_indices);
    total.waiting.clone_from(&one.waiting);
}
