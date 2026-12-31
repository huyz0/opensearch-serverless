//! The elected manager's loop (the leader half of 3.10.0's `Coordinator`
//! with `ClusterManagerService`): join requests become join tasks, task
//! batches become publications, a committed publication is applied, then
//! the role goes to a Java node that can win the next election or the
//! voting configuration moves.
//!
//! A Rust node leads only once its caretaker found no Java node to hand
//! the role to ([`oss_stock_manager::caretaker::Handover`]), and hands it
//! on as soon as a publication completes on a Java node that could win
//! (ADR 0227: the Java nodes lead first). It stops leading
//! ([`Effect::SteppedDown`]) when a publication fails or cannot start,
//! when applying its state fails, when it abdicates, when it sees a later
//! term with no publication in flight (where the Java's leader moves to
//! that term and stands at once, this one leaves standing to the
//! caretaker), or when the host steps it down for a message of a later
//! term.
//!
//! Sans-IO. The host's duties:
//!
//! - Send each [`Effect`] in order. A publication's own node is handled
//!   inside: this node accepts and commits its state without the host.
//!   [`Effect::Committed`], [`Effect::NodeAck`] and [`Effect::Abdicated`]
//!   are for the host's log and, later, its lag detector.
//! - [`Effect::SteppedDown`] and [`Effect::Halted`] come last, after an
//!   answer to every task; the host sends everything before them, then
//!   takes the state back with [`Leader::into_handback`] (not after a halt).
//!   A state already handed to apply is committed and is the state handed
//!   back: the host finishes applying it. Validations still out and the
//!   answer to [`Effect::Join`] go to the follower.
//! - Feed back each node's answers by the version they were sent for:
//!   [`Leader::publish_response`], [`Leader::publish_failed`],
//!   [`Leader::commit_response`]. Answers to the last finished
//!   publication still count until the next one is applied.
//! - Apply each [`Effect::Apply`] state in version order, then call
//!   [`Leader::applied`] (or [`Leader::apply_failed`]).
//! - Route join requests, pre-votes and leader checks here while it
//!   leads. A start-join, publication, commit or follower check of a
//!   later term, or a join of a later term ([`Leader::join_request`]
//!   hands it back), steps it down ([`Leader::step_down`]); the host
//!   takes the state back ([`Leader::into_handback`]) and gives the
//!   message to the follower.
//! - Call [`Leader::wake`] at [`Leader::next_wake_ms`].
//! - On [`Effect::Halted`], send the answers before it, drop the leader
//!   and reopen the persisted state: nothing more may come from it.
//!
//! Departures from the Java, listed in the spec: a batch still in flight
//! when the leader steps down fails `FailedToCommit` even when its state
//! committed; a node of a later term's join is handed back rather than
//! held; the abdication target is a voter first where the Java picks at
//! random, and the Rust leader always hands on when it can (ADR 0227);
//! tasks wait in a bounded queue.

mod effects;
mod exec;
mod incoming;
mod round;
mod routing;

use std::collections::VecDeque;
use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::Join;
use oss_stock_manager::caretaker::Handover;
use oss_stock_manager::state::term_of;
use oss_stock_manager::{CoordinationState, ElectionStrategy, PersistedState};
use oss_transport::node::DiscoveryNode;

pub use effects::{Effect, Handback, LeaderSettings, LeaderTask, StateBudget, TaskKey, Unbounded};
pub use routing::{Allocator, NODE_LEFT_SOURCE, POST_JOIN_REROUTE, REROUTE_SOURCE};

use crate::joins::JoinIntake;
use crate::service::TaskFailure;
use crate::service::{ManagerService, Outcome};
use crate::tasks::{PendingTask, Priority, Queued};
use round::Round;
use routing::Reroutes;

/// Where the leader is in its life.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Life {
    Leading,
    Down,
    Halted,
}

/// The bounds a leader works within.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most cluster-state update tasks queued.
    pub queued_tasks: usize,
}

/// An elected Rust cluster manager.
pub struct Leader<P, S, C> {
    coordination: CoordinationState<P, S>,
    local: DiscoveryNode,
    max_term_seen: i64,
    last_join: Option<Join>,
    discovered: Vec<DiscoveryNode>,
    applied: Arc<ClusterState>,
    service: ManagerService<TaskKey, LeaderTask<C>>,
    intake: JoinIntake<C>,
    round: Option<Round>,
    trailing: Option<Round>,
    settings: LeaderSettings,
    limits: Limits,
    budget: Box<dyn StateBudget + Send>,
    allocator: Box<dyn Allocator + Send>,
    reroutes: Reroutes,
    /// Removals and the reroute the queue had no room for, submitted
    /// once it has: at most one removal per node of the state.
    owed_removals: VecDeque<(DiscoveryNode, String)>,
    owed_reroute: Option<(Priority, String)>,
    reconfiguring: bool,
    life: Life,
    effects: VecDeque<Effect<C>>,
}

impl<P: PersistedState, S: ElectionStrategy, C> Leader<P, S, C> {
    /// The leader of what a caretaker handed over: its committed state,
    /// published in its term and applied by the host, names `local` the
    /// manager.
    /// `new_uuid` draws each published state's UUID; `allocator` runs
    /// the shard allocation rounds of joins, node removals and reroutes.
    ///
    /// # Errors
    ///
    /// The hand-over back, when its election is not won, its state is of
    /// another term or names another manager, or it saw a later term.
    pub fn new(
        handover: Handover<P, S>,
        local: DiscoveryNode,
        limits: Limits,
        settings: LeaderSettings,
        budget: Box<dyn StateBudget + Send>,
        allocator: Box<dyn Allocator + Send>,
        new_uuid: Box<dyn FnMut() -> String + Send>,
    ) -> Result<Self, Box<Handover<P, S>>> {
        let state = handover.coordination.last_accepted();
        let term = handover.coordination.current_term();
        if !handover.coordination.election_won()
            || term_of(state) != term
            || handover.max_term_seen != term
            || state.nodes.cluster_manager.as_deref() != Some(local.id.as_str())
        {
            return Err(Box::new(handover));
        }
        // ALLOC: one shared copy of the committed state, the one applied.
        let applied = Arc::new(state.clone());
        let mut service = ManagerService::new(limits.queued_tasks, new_uuid);
        service.became_leader();
        // A leader holds no request, so the bound never applies.
        let mut intake = JoinIntake::new(0);
        let _ = intake.became_leader();
        Ok(Self {
            coordination: handover.coordination,
            local,
            max_term_seen: handover.max_term_seen,
            last_join: handover.last_join,
            discovered: handover.discovered,
            applied,
            service,
            intake,
            round: None,
            trailing: None,
            settings,
            limits,
            budget,
            allocator,
            reroutes: Reroutes::default(),
            owed_removals: VecDeque::new(),
            owed_reroute: None,
            reconfiguring: false,
            life: Life::Leading,
            effects: VecDeque::new(),
        })
    }

    /// The next thing for the host to do, in order.
    pub fn poll(&mut self) -> Option<Effect<C>> {
        self.effects.pop_front()
    }

    /// Whether it still leads.
    pub fn is_leading(&self) -> bool {
        self.life == Life::Leading
    }

    /// The coordination state.
    pub fn coordination(&self) -> &CoordinationState<P, S> {
        &self.coordination
    }

    /// The state applied last, which task batches run on and joining
    /// nodes validate.
    pub fn state(&self) -> &Arc<ClusterState> {
        &self.applied
    }

    /// The tasks queued (`pendingTasks`), in the order they run.
    pub fn pending_tasks(&self, now_ms: u64) -> Vec<PendingTask> {
        self.service.pending(now_ms)
    }

    /// The highest term seen.
    pub fn max_term_seen(&self) -> i64 {
        self.max_term_seen
    }

    /// The cluster-manager-eligible peers the caretaker's discovery found.
    pub fn discovered(&self) -> &[DiscoveryNode] {
        &self.discovered
    }

    /// The state of the publication at `version` and the state it
    /// follows, for the bodies sent: the current publication's or the
    /// last finished one's.
    pub fn publishing(&self, version: i64) -> Option<(&ClusterState, &ClusterState)> {
        [&self.round, &self.trailing]
            .into_iter()
            .flatten()
            .find(|r| r.version() == version)
            .map(|r| (r.state.as_ref(), r.previous.as_ref()))
    }

    /// New dynamic settings, read from the applied cluster settings.
    pub fn set_settings(&mut self, settings: LeaderSettings) {
        self.settings = settings;
    }

    /// `Coordinator.removeNode`: queues the node's removal
    /// (`node-left`, `IMMEDIATE`). Not leading, nothing happens. The
    /// Java's queue has no bound: past the bound, a removal of a node
    /// still in the state is held and queued once there is room.
    pub fn remove_node(&mut self, node: DiscoveryNode, reason: &str, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        // ALLOC: the removal's reason, kept with its task.
        self.owe_removal(node, reason.to_owned());
        self.drive(now_ms);
    }

    /// `RerouteService.reroute`: a reroute at `priority` unless one at
    /// the same or a more urgent priority is pending. The host asks for
    /// one when its gateway fetches are answered or a round asked for
    /// another.
    pub fn reroute(&mut self, reason: &str, priority: Priority, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        self.request_reroute(reason, priority, now_ms);
        self.drive(now_ms);
    }

    /// Holds a removal for [`Self::submit_owed`], once per process of a
    /// node still in the state; a removal of any other does nothing.
    fn owe_removal(&mut self, node: DiscoveryNode, reason: String) {
        let present = self
            .applied
            .nodes
            .nodes
            .get(&node.id)
            .is_some_and(|n| n.ephemeral_id == node.ephemeral_id);
        let owed = self
            .owed_removals
            .iter()
            .any(|(n, _)| n.ephemeral_id == node.ephemeral_id);
        if present && !owed {
            // ALLOC: at most one held removal per node of the state.
            self.owed_removals.push_back((node, reason));
        }
    }

    /// Submits the held removals, then the held reroute, while the queue
    /// has room.
    fn submit_owed(&mut self, now_ms: u64) {
        while self.service.has_room(1) {
            let Some((node, reason)) = self.owed_removals.pop_front() else {
                break;
            };
            let task = LeaderTask::NodeLeft {
                // ALLOC: the removed node, one per task.
                node: Box::new(node),
                reason,
            };
            let submitted = self.service.submit(
                TaskKey::NodeLeft,
                Priority::Immediate,
                NODE_LEFT_SOURCE,
                vec![task],
                now_ms,
                None,
            );
            debug_assert!(submitted.is_ok(), "room was checked");
        }
        if let Some((priority, reason)) = self.owed_reroute.take() {
            self.request_reroute(&reason, priority, now_ms);
        }
    }

    /// Submits a reroute task unless the pending one covers it. With no
    /// room, the most urgent request is held for [`Self::submit_owed`].
    fn request_reroute(&mut self, reason: &str, priority: Priority, now_ms: u64) {
        if self.reroutes.covers(priority) {
            return;
        }
        if !self.service.has_room(1) {
            if self
                .owed_reroute
                .as_ref()
                .is_none_or(|(owed, _)| priority < *owed)
            {
                // ALLOC: the held reroute's reason, one at a time.
                self.owed_reroute = Some((priority, reason.to_owned()));
            }
            return;
        }
        let generation = self.reroutes.start(priority);
        let task = LeaderTask::Reroute {
            generation,
            // ALLOC: the reroute's reason, kept with its task.
            reason: reason.to_owned(),
        };
        // ALLOC: the task's source, `cluster_reroute(<reason>)`.
        let source = format!("{REROUTE_SOURCE}({reason})");
        let submitted = self.service.submit(
            TaskKey::Reroute,
            priority,
            &source,
            vec![task],
            now_ms,
            None,
        );
        debug_assert!(submitted.is_ok(), "room was checked");
    }

    /// The host steps it down: a message of a later term arrived.
    pub fn step_down(&mut self, reason: &str) {
        self.become_candidate(reason);
    }

    /// The coordination state back, with the last vote and the highest
    /// term seen, for the follower; nothing after a halt, as the state in
    /// memory may not be the one on disk.
    pub fn into_handback(self) -> Option<Handback<P, S>> {
        if self.life == Life::Halted {
            return None;
        }
        Some(Handback {
            coordination: self.coordination,
            last_join: self.last_join,
            max_term_seen: self.max_term_seen,
        })
    }

    /// Tasks past their time-out fail; a publication past
    /// `cluster.publish.timeout` is cancelled.
    pub fn wake(&mut self, now_ms: u64) {
        if self.life != Life::Leading {
            return;
        }
        let expired = self.service.expire(now_ms);
        self.answer(expired.into_iter().map(|(task, f)| (task, Err(f))));
        if let Some(version) = self
            .round
            .as_ref()
            .filter(|r| !r.is_finished() && now_ms >= r.deadline_ms)
            .map(Round::version)
        {
            let reason = format!("timed out after {}ms", self.settings.publish_timeout_ms);
            self.on_round(version, now_ms, |publication, _| {
                publication.cancel(&reason)
            });
        }
        self.drive(now_ms);
    }

    /// When [`Self::wake`] is due next.
    pub fn next_wake_ms(&self) -> Option<u64> {
        if self.life != Life::Leading {
            return None;
        }
        let publication = self
            .round
            .as_ref()
            .filter(|r| !r.is_finished())
            .map(|r| r.deadline_ms);
        [publication, self.service.next_deadline_ms()]
            .into_iter()
            .flatten()
            .min()
    }

    /// Runs task batches until one publishes or none is left.
    fn drive(&mut self, now_ms: u64) {
        self.submit_owed(now_ms);
        // Stepped down, the service runs nothing: its queue was emptied.
        while self.round.is_none() {
            self.submit_owed(now_ms);
            let mut executors = exec::Executors {
                local: &self.local,
                coordination: &self.coordination,
                auto_shrink: self.settings.auto_shrink,
                allocator: &mut *self.allocator,
                reroutes: &mut self.reroutes,
                now_ms,
                post_join_reroute: false,
            };
            let step = self.service.run_next(&self.applied, &mut executors, now_ms);
            if executors.post_join_reroute {
                self.request_reroute(POST_JOIN_REROUTE, Priority::High, now_ms);
            }
            match step {
                crate::service::Step::Idle => return,
                crate::service::Step::Done(outcomes) => self.answer(outcomes),
                crate::service::Step::Publish { state, refused } => {
                    self.answer(refused.into_iter().map(|(task, f)| (task, Err(f))));
                    self.start_round(*state, now_ms);
                }
            }
        }
    }

    /// Tells each task how it went.
    fn answer(&mut self, outcomes: impl IntoIterator<Item = Outcome<LeaderTask<C>>>) {
        for (queued, result) in outcomes {
            let Queued { task, source, .. } = queued;
            match task {
                LeaderTask::Join { call, .. } => {
                    self.effects.push_back(Effect::JoinAnswer { call, result });
                }
                // Run or not, a later need schedules another.
                LeaderTask::Reconfigure => self.reconfiguring = false,
                // The Java's removals and reroutes only log how they went;
                // a failure of their own is the host's to log.
                LeaderTask::NodeLeft { .. } | LeaderTask::Reroute { .. } => match result {
                    Err(failure) if failure != TaskFailure::NotClusterManager => {
                        self.effects
                            .push_back(Effect::TaskFailed { source, failure });
                    }
                    _ => {}
                },
            }
        }
    }

    /// `becomeCandidate`: the publication in flight and every queued task
    /// fail, and the host takes the state back.
    fn become_candidate(&mut self, reason: &str) {
        if self.life != Life::Leading {
            return;
        }
        self.leave(Life::Down, &format!("become candidate: {reason}"));
        self.effects.push_back(Effect::SteppedDown {
            reason: reason.to_owned(),
        });
    }

    /// A write failed: as stepping down, every task answered first, then
    /// nothing more.
    fn halt(&mut self, error: String) {
        if self.life == Life::Halted {
            return;
        }
        self.leave(Life::Halted, &error);
        self.effects.push_back(Effect::Halted { error });
    }

    fn leave(&mut self, life: Life, reason: &str) {
        self.life = life;
        self.trailing = None;
        if let Some(round) = self.round.take() {
            let version = round.version();
            self.budget.release(version);
            let failed = self.service.published(version, Err(reason.to_owned()));
            if let Some(published) = failed {
                self.answer(published.outcomes);
            }
        }
        let queued = self.service.stepped_down();
        self.answer(queued.into_iter().map(|(task, f)| (task, Err(f))));
        self.intake.became_candidate();
    }

    /// `updateMaxTermSeen`'s term bump: a later term seen with no
    /// publication in flight makes the leader stand again.
    fn check_term_bump(&mut self) {
        if self.life == Life::Leading
            && self.round.is_none()
            && self.max_term_seen > self.coordination.current_term()
        {
            self.become_candidate("updateMaxTermSeen");
        }
    }
}
