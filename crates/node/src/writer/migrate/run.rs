//! One migration run on the node that writes every source shard (slice 1):
//! each shard converges, the run waits for its signal, then every shard is
//! fenced together around one cutover, and the pins are let go.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use oss_writer::bulk::IndexInfo;

use super::super::WriterRole;
use super::guard::Guard;
use super::shard::{Converged, Fenced, ShardJob};
use super::sink::Sink;
use super::subset::{Kind, Subset};

/// The error a nested fence returns when a shard inside it held too long:
/// the whole fence is tried again.
const HELD_TOO_LONG: &str = "a shard of the fence held its writes too long";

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

    /// Whether the run may go on to its fence: its signal arrived, or it
    /// waits for none.
    fn may_fence(&self) -> bool;

    /// Moves the aliases to the target, while every source shard is held.
    ///
    /// # Errors
    ///
    /// The change was refused: nothing is cut over.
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
        let ran = self.converge_and_fence(plan, &jobs, sink, hooks, &mut converged);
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
            if hooks.cancelled() {
                return Ok(Ran::Cancelled);
            }
            converged.push(self.migrate_converge(job, sink)?);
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
        let mut tries = 0u32;
        loop {
            if hooks.cancelled() {
                return Ok(Ran::Cancelled);
            }
            match self.fence_from(0, plan, jobs, sink, converged, &guard, hooks) {
                Ok(Fenced::CutOver { .. }) => break,
                Ok(Fenced::TooLong) => {}
                Err(e) if e == HELD_TOO_LONG => {}
                Err(e) => return Err(e),
            }
            tries = tries.saturating_add(1);
            if tries >= plan.fence_tries {
                // ALLOC: error path; one message.
                return Err(format!(
                    "the fence held the source's writes past {} ms on each of {tries} tries",
                    plan.hold.as_millis()
                ));
            }
        }
        let (copied, tail) = totals(converged);
        Ok(Ran::CutOver { copied, tail })
    }

    /// Fences shard `at` and, inside its hold, the shards after it; the
    /// last one's cutover moves the aliases.
    #[allow(clippy::too_many_arguments)]
    fn fence_from(
        &self,
        at: usize,
        plan: &RunPlan<'_>,
        jobs: &[ShardJob<'_>],
        sink: &mut dyn Sink,
        converged: &mut [Converged],
        guard: &Arc<Guard>,
        hooks: &dyn RunHooks,
    ) -> Result<Fenced, String> {
        let (Some(job), Some((here, rest))) = (jobs.get(at), converged.split_first_mut()) else {
            return Err("a migration has no shard to fence".to_owned());
        };
        // The fence lends its sink to the cutover, for the inner fences.
        let mut inner = |sink: &mut dyn Sink| -> Result<(), String> {
            if rest.is_empty() {
                return hooks.cutover();
            }
            match self.fence_from(at.saturating_add(1), plan, jobs, sink, rest, guard, hooks)? {
                Fenced::CutOver { .. } => Ok(()),
                Fenced::TooLong => Err(HELD_TOO_LONG.to_owned()),
            }
        };
        self.migrate_fence(job, sink, here, plan.hold, guard, &mut inner)
    }
}
