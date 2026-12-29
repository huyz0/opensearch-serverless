//! One migration run on the node that writes every source shard: each shard
//! converges, the run waits for its signal, catches every shard up again,
//! then fences them all together around one cutover, and the pins are let
//! go.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_writer::bulk::IndexInfo;

use super::super::WriterRole;
use super::count::{Check, Checked};
use super::guard::Guard;
use super::shard::{Converged, Fenced, ShardJob};
use super::sink::Sink;
use super::subset::{Kind, Subset};

/// The error a nested fence returns when a shard inside it held too long:
/// the whole fence is tried again.
pub(super) const HELD_TOO_LONG: &str = "a shard of the fence held its writes too long";

/// How a failure that resuming would not mend begins: the check before the
/// cutover found the target and the source apart.
pub(super) const MISMATCH: &str = "the check before the cutover failed";
/// A later run into the target sealed this one.
pub(super) const REPLACED: &str = "another migration into";
/// The target refused a document, then its HTTP status.
pub(super) const REFUSED_DOC: &str = "the target refused a migrated document (";
/// The run's thread panicked.
const PANICKED: &str = "the migration panicked";

/// Failures another try meets again, wherever they stand in a reason: a
/// seal a later run moved, a source shard on a log or disks a run cannot
/// read, and a document the run cannot carry.
const NEVER_PASS: [&str; 6] = [
    super::seal::SEALED,
    "it cannot be migrated yet",
    "has a source that is not UTF-8",
    "has no sequence number",
    "holds an id that does not decode",
    "was deleted",
];

/// The target's refusal of a whole bulk, then its HTTP status.
const BULK_FAILED: &str = "the target bulk failed (";

/// Whether a run that failed for `reason` may succeed if resumed: every
/// failure but a check that found the target and source apart, a later run
/// into the target, one of the never-passing failures, a bulk or a document the target
/// refused with a status other than 429 or 5xx, and a panic.
#[must_use]
pub fn may_pass(reason: &str) -> bool {
    if reason.starts_with(MISMATCH)
        || reason.starts_with(REPLACED)
        || reason.starts_with(PANICKED)
        || NEVER_PASS.iter().any(|never| reason.contains(never))
    {
        return false;
    }
    let refused = [REFUSED_DOC, BULK_FAILED]
        .iter()
        .find_map(|prefix| reason.split_once(prefix).map(|(_, rest)| rest));
    match refused {
        Some(rest) => {
            let status: u16 = rest
                .split(')')
                .next()
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            status == 429 || status >= 500
        }
        None => true,
    }
}

/// The error the innermost fence returns when the run was cancelled while
/// every shard was held: nothing is cut over.
const CANCELLED: &str = "the migration was cancelled during its fence";

/// What a run is asked to do.
pub struct RunPlan<'a> {
    /// The source index, as the writer knows it.
    pub source: &'a IndexInfo,
    /// The target index's name.
    pub target: &'a str,
    /// The subset; none copies every document.
    pub subset: Option<&'a Subset>,
    /// How the target compares each field the subset names.
    pub kinds: &'a HashMap<String, Kind>,
    /// This node's id.
    pub node: &'a str,
    /// The most operations, and source bytes, of one bulk.
    pub bulk: (usize, usize),
    /// The pin's time and blob bound.
    pub pin: (Duration, u64),
    /// Records left unread below which a shard has converged, and the most
    /// tail rounds before it gives up.
    pub converge: (u64, u64),
    /// How long the fence may hold the source's writes.
    pub hold: Duration,
    /// How long the source's guard lasts after the cutover.
    pub guard: Duration,
    /// How many times a fence held too long is tried again.
    pub fence_tries: u32,
    /// The check made inside the fence before the cutover; none cuts over
    /// unchecked.
    pub check: Option<Check<'a>>,
    /// The target to sweep once every shard is copied, before the tail:
    /// a resumed run's, whose target may hold documents the source
    /// deleted, or that left the subset, while no run read its writes.
    pub sweep: Option<&'a IndexInfo>,
}

/// What a run tells its caller, and asks of it.
pub trait RunHooks {
    /// The run reached the catching-up phase, having copied `copied`
    /// documents and read `tail` tail records.
    ///
    /// # Errors
    ///
    /// The record could not be moved on: the run stops.
    fn caught_up(&self, copied: u64, tail: u64) -> Result<(), String>;

    /// Whether the run was cancelled.
    fn cancelled(&self) -> bool;

    /// Waits until this node may copy one more source shard, and holds that
    /// leave until `copied` is called; `false` when cancelled meanwhile.
    fn may_copy(&self) -> bool {
        true
    }

    /// The shard `may_copy` let start has converged or failed.
    fn copied(&self) {}

    /// Whether the run may go on to its fence: its signal arrived, or it
    /// waits for none.
    fn may_fence(&self) -> bool;

    /// Moves the aliases to the target, while every source shard is held.
    /// Once any alias moved it must answer `Ok`, so the source is guarded.
    ///
    /// # Errors
    ///
    /// No alias could be moved: nothing is cut over.
    fn cutover(&self) -> Result<(), String>;
}

/// How a run ended.
#[derive(Debug, PartialEq, Eq)]
pub enum Ran {
    /// Cut over, with the documents copied and the tail records read.
    CutOver {
        /// Documents the copies handed to the subset rule.
        copied: u64,
        /// Tail records handed to the subset rule.
        tail: u64,
    },
    /// Cancelled before its fence.
    Cancelled,
}

/// Tells the hooks a shard's copy ended when dropped, a panic included.
struct Copied<'a>(&'a dyn RunHooks);

impl Drop for Copied<'_> {
    fn drop(&mut self) {
        self.0.copied();
    }
}

/// The wait after a try whose target could not be opened and counted,
/// times the tries so far.
const WARM_RETRY: Duration = Duration::from_millis(500);

/// How often a run waiting for its signal looks again.
const SIGNAL_POLL: Duration = Duration::from_millis(50);

impl WriterRole {
    /// Runs a migration of every shard of `plan.source` into its target.
    ///
    /// # Errors
    ///
    /// A shard not converging or not held here, the target refusing a
    /// write, the cutover refused, or the fence held too long on every try.
    pub fn migrate_run(
        &self,
        plan: &RunPlan<'_>,
        sink: &mut dyn Sink,
        hooks: &dyn RunHooks,
    ) -> Result<Ran, String> {
        let kinds = |field: &str| plan.kinds.get(field).cloned();
        let shards: Vec<u32> = (0..plan.source.shards).collect();
        // ALLOC: one job a source shard.
        let jobs: Vec<ShardJob<'_>> = shards
            .iter()
            .map(|shard| ShardJob {
                index: plan.source,
                shard: *shard,
                target: plan.target,
                subset: plan.subset,
                kinds: &kinds,
                node: plan.node,
                bulk: plan.bulk,
                pin: plan.pin,
                converge: plan.converge,
            })
            .collect();
        // ALLOC: one converged shard a source shard.
        let mut converged: Vec<Converged> = Vec::with_capacity(jobs.len());
        // A panic still lets go of the pins taken so far.
        let ran = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.converge_and_fence(plan, &jobs, sink, hooks, &mut converged)
        }))
        .unwrap_or_else(|_| Err(PANICKED.to_owned()));
        for c in &converged {
            self.migrate_unpin(c);
        }
        ran
    }

    fn converge_and_fence(
        &self,
        plan: &RunPlan<'_>,
        jobs: &[ShardJob<'_>],
        sink: &mut dyn Sink,
        hooks: &dyn RunHooks,
        converged: &mut Vec<Converged>,
    ) -> Result<Ran, String> {
        for job in jobs {
            if hooks.cancelled() || !hooks.may_copy() {
                return Ok(Ran::Cancelled);
            }
            let done = Copied(hooks);
            let one = self.migrate_converge(job, sink);
            drop(done);
            converged.push(one?);
        }
        if let Some(target) = plan.sweep {
            self.migrate_sweep(target, jobs, sink)?;
        }
        let totals = |converged: &[Converged]| {
            converged.iter().fold((0u64, 0u64), |(c, t), s| {
                (c.saturating_add(s.copied), t.saturating_add(s.tail))
            })
        };
        let (copied, tail) = totals(converged);
        hooks.caught_up(copied, tail)?;
        while !hooks.may_fence() {
            if hooks.cancelled() {
                return Ok(Ran::Cancelled);
            }
            for (job, shard) in jobs.iter().zip(converged.iter_mut()) {
                self.migrate_tail_round(job, sink, shard)?;
            }
            std::thread::sleep(SIGNAL_POLL);
        }
        let guard = Arc::new(Guard::new(
            plan.target,
            plan.subset.cloned(),
            plan.kinds.clone(),
            plan.guard,
        ));
        let checked = plan.check.as_ref().map(|check| Checked {
            hooks,
            role: self,
            check,
            source: &plan.source.name,
            // ALLOC: one handle a source shard.
            slots: converged.iter().map(|c| Arc::clone(&c.slot)).collect(),
            deadline: std::cell::Cell::new(Instant::now()),
            failed: std::cell::RefCell::new(None),
        });
        // The target's shards here stay open and unmoved while it is counted.
        let _target = plan
            .check
            .as_ref()
            .map(|c| self.splits.guards.migrating(&c.target.uuid));
        let fence_hooks: &dyn RunHooks = match &checked {
            Some(c) => c,
            None => hooks,
        };
        let mut tries = 0u32;
        loop {
            if hooks.cancelled() {
                return Ok(Ran::Cancelled);
            }
            // The shards converged one after another, and a fence that held
            // too long read none of its tail: each catches up first.
            self.catch_up(plan, jobs, sink, converged)?;
            // Opened and refreshed before the hold, so the hold's count
            // opens nothing; a failure is said if every try fails.
            let warmed = checked.as_ref().map_or(Ok(()), Checked::warm);
            // One deadline for every shard's hold, the cutover's check
            // included, taken before the first shard is held.
            let deadline = Instant::now()
                .checked_add(plan.hold)
                .unwrap_or_else(Instant::now);
            if let Some(c) = &checked {
                c.deadline.set(deadline);
            }
            let warmed_failed = warmed.is_err();
            let fenced = match warmed {
                Ok(()) => self.fence_from(0, jobs, sink, converged, &guard, fence_hooks, deadline),
                Err(_) => Ok(Fenced::TooLong),
            };
            match fenced {
                Ok(Fenced::CutOver { .. }) => break,
                Ok(Fenced::TooLong) => {}
                Err(e) if e == HELD_TOO_LONG => {}
                Err(e) if e == CANCELLED => return Ok(Ran::Cancelled),
                Err(e) => return Err(e),
            }
            tries = tries.saturating_add(1);
            if warmed_failed {
                // A lease or a holder that moves settles in a moment: the
                // next try waits for it rather than following at once.
                std::thread::sleep(WARM_RETRY.saturating_mul(tries));
            }
            if tries >= plan.fence_tries {
                // ALLOC: error path; one message.
                let why = checked.as_ref().and_then(Checked::last_failure).map_or_else(
                    || {
                        format!(
                            "the fence held the source's writes past {} ms on each of {tries} tries",
                            plan.hold.as_millis()
                        )
                    },
                    // ALLOC: error path; one message.
                    |e| format!("the last of {tries} tries of the check before the cutover could not count: {e}"),
                );
                return Err(why);
            }
        }
        let (copied, tail) = totals(converged);
        Ok(Ran::CutOver { copied, tail })
    }

    /// Tail rounds on every shard until each read at most the converged
    /// count in a round, at most the plan's rounds.
    fn catch_up(
        &self,
        plan: &RunPlan<'_>,
        jobs: &[ShardJob<'_>],
        sink: &mut dyn Sink,
        converged: &mut [Converged],
    ) -> Result<(), String> {
        let (enough, rounds) = plan.converge;
        for _ in 0..rounds.max(1) {
            let mut most = 0u64;
            for (job, shard) in jobs.iter().zip(converged.iter_mut()) {
                most = most.max(self.migrate_tail_round(job, sink, shard)?);
            }
            if most <= enough {
                break;
            }
        }
        Ok(())
    }

    /// Fences shard `at` and, inside its hold, the shards after it, all by
    /// `deadline`; the last one's cutover moves the aliases.
    #[allow(clippy::too_many_arguments)]
    fn fence_from(
        &self,
        at: usize,
        jobs: &[ShardJob<'_>],
        sink: &mut dyn Sink,
        converged: &mut [Converged],
        guard: &Arc<Guard>,
        hooks: &dyn RunHooks,
        deadline: Instant,
    ) -> Result<Fenced, String> {
        let (Some(job), Some((here, rest))) = (jobs.get(at), converged.split_first_mut()) else {
            return Err("a migration has no shard to fence".to_owned());
        };
        // The fence lends its sink to the cutover, for the inner fences.
        let mut inner = |sink: &mut dyn Sink| -> Result<(), String> {
            if rest.is_empty() {
                // The last point a cancel stops the run: every shard is held
                // and nothing moved yet.
                if hooks.cancelled() {
                    return Err(CANCELLED.to_owned());
                }
                return hooks.cutover();
            }
            let next = at.saturating_add(1);
            match self.fence_from(next, jobs, sink, rest, guard, hooks, deadline)? {
                Fenced::CutOver { .. } => Ok(()),
                Fenced::TooLong => Err(HELD_TOO_LONG.to_owned()),
            }
        };
        self.migrate_fence(job, sink, here, deadline, guard, &mut inner)
    }
}
