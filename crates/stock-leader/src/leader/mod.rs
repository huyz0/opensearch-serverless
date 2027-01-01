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
//!   [`Effect::Committed`], [`Effect::NodeAck`], [`Effect::Abdicated`]
//!   and [`Effect::TaskFailed`] are for the host's log.
//! - Send each [`Effect::FollowerCheck`] with its term, waiting at most
//!   its time-out, and call [`Leader::follower_check_answered`] exactly
//!   once per check: [`crate::CheckAnswer::Unreachable`] for a connection
//!   failure, [`crate::CheckAnswer::Unhealthy`] for
//!   `NodeHealthCheckFailureException`, [`crate::CheckAnswer::Failed`]
//!   for a time-out or any other failure. A check never answered leaves
//!   its node unchecked. Call [`Leader::disconnected`] for each dropped
//!   connection to a node. The leader removes failed and lagging nodes
//!   itself; answers after it stepped down are ignored.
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
//! tasks wait in a bounded queue; the lag detector starts with the first
//! publication of this leader, not the caretaker's electing one.

mod acks;
mod admin;
mod checks;
mod effects;
mod exec;
mod incoming;
mod mapping;
mod pump;
mod round;
mod routing;
mod shards;

use std::collections::VecDeque;
use std::sync::Arc;

use oss_stock_cluster_state::ClusterState;
use oss_stock_coordination::wire::Join;
use oss_stock_manager::caretaker::Handover;
use oss_stock_manager::state::term_of;
use oss_stock_manager::{CoordinationState, ElectionStrategy, PersistedState};
use oss_transport::node::DiscoveryNode;

pub use admin::{AdminOp, AdminTimeouts};
pub use checks::LAGGING;
pub use effects::{
    Effect, Handback, LeaderSettings, LeaderTask, MappingFailure, StateBudget, TaskKey, Unbounded,
};
pub use mapping::{MAX_QUEUED_SOURCE_BYTES, MAX_SOURCE_BYTES, MappingTask};
pub use routing::{Allocator, NODE_LEFT_SOURCE, POST_JOIN_REROUTE, REROUTE_SOURCE};
pub use shards::{FailedCopy, SHARD_FAILED_SOURCE, STARTED_REROUTE, ShardCopy};

use crate::followers::FollowersChecker;
use crate::joins::JoinIntake;
use crate::lag::LagDetector;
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
    /// The most lag checks kept per node (at least two).
    pub lag_checks: usize,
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
    followers: FollowersChecker,
    lag: LagDetector,
    /// Removals and the reroute the queue had no room for, submitted
    /// once it has: at most one removal per node of the state.
    owed_removals: VecDeque<(DiscoveryNode, String)>,
    owed_reroute: Option<(Priority, String)>,
    reconfiguring: bool,
    /// The acknowledged tasks' calls, until answered.
    acks: acks::Books<C>,
    /// The number of the last unbatched task.
    unbatched: u64,
    /// The merge failures of the last mapping batch, by ack id.
    mapping_failures: Vec<(u64, oss_stock_mapping::Failure)>,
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
        let mut leader = Self {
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
            followers: FollowersChecker::new(settings.follower_check),
            lag: LagDetector::new(settings.lag_timeout_ms, limits.lag_checks),
            owed_removals: VecDeque::new(),
            owed_reroute: None,
            reconfiguring: false,
            acks: acks::Books::default(),
            unbatched: 0,
            mapping_failures: Vec::new(),
            life: Life::Leading,
            effects: VecDeque::new(),
        };
        leader.start_checks();
        Ok(leader)
    }

    /// The nodes of the state handed over are checked and tracked at
    /// once, as the Java's are from the publication that elected it.
    fn start_checks(&mut self) {
        let applied = Arc::clone(&self.applied);
        let steps = self.followers.set_nodes(&applied.nodes, &self.local.id);
        // Setting nodes only sends checks: no time is read.
        self.check_steps(steps, 0);
        self.lag.set_tracked(&applied.nodes, &self.local.id);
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

    /// How many tasks [`Leader::pending_tasks`] lists and the longest wait
    /// of one not yet executing, in milliseconds, without listing them.
    pub fn task_load(&self, now_ms: u64) -> (usize, u64) {
        self.service.load(now_ms)
    }

    /// Whether it leads with nothing to do until a request, an answer or
    /// a wake: no task queued or held back, no publication in flight. A
    /// reroute asked for runs as a task, so once idle again it has run.
    pub fn is_idle(&self) -> bool {
        self.life == Life::Leading
            && self.round.is_none()
            && self.service.queued() == 0
            && self.owed_removals.is_empty()
            && self.owed_reroute.is_none()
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
        self.followers.set_settings(settings.follower_check);
        self.lag.set_timeout(settings.lag_timeout_ms);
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
        self.acks.expire(now_ms, &mut self.effects);
        self.wake_checks(now_ms);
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
        [
            publication,
            self.service.next_deadline_ms(),
            self.next_check_ms(),
            self.acks.next_deadline_ms(),
        ]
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
                mapping: mapping::MappingOut::default(),
                admin: None,
            };
            let step = self.service.run_next(&self.applied, &mut executors, now_ms);
            let post_join_reroute = executors.post_join_reroute;
            let mapping = executors.mapping;
            let admin = executors.admin;
            self.acks.mapping.ran(&mapping.ran);
            self.acks.admin.ran(admin.as_slice());
            self.mapping_failures = mapping.failures;
            if post_join_reroute {
                self.request_reroute(POST_JOIN_REROUTE, Priority::High, now_ms);
            }
            match step {
                crate::service::Step::Idle => return,
                crate::service::Step::Done(outcomes) => self.answer(outcomes),
                crate::service::Step::Publish { state, refused } => {
                    self.answer(refused.into_iter().map(|(task, f)| (task, Err(f))));
                    let (version, nodes) = (state.version, state.nodes.nodes.len());
                    self.acks
                        .mapping
                        .publishing(&mapping.succeeded, version, nodes);
                    self.acks.admin.publishing(admin.as_slice(), version, nodes);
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
                // The Java logs a started shard's commit failure at debug.
                LeaderTask::ShardStarted { .. } => match result {
                    Err(TaskFailure::NotClusterManager | TaskFailure::FailedToCommit(_))
                    | Ok(()) => {}
                    Err(failure) => {
                        self.effects
                            .push_back(Effect::TaskFailed { source, failure });
                    }
                },
                LeaderTask::ShardFailed { call, .. } => {
                    self.effects
                        .push_back(Effect::ShardFailedAnswer { call, result });
                }
                LeaderTask::PutMapping { ack, .. } => self.mapping_answered(ack, result),
                LeaderTask::Admin { ack, .. } => self.admin_answered(ack, result),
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
        self.followers.clear();
        self.lag.clear();
        self.acks.stop(&mut self.effects);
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
