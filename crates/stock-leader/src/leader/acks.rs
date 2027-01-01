//! Acknowledged tasks: a mapping update or a metadata task answers
//! whether every node of the state it published applied it within its ack
//! timeout (`ClusterManagerService.AckCountDownListener`). Each kind keeps
//! its own book, so the throttler counts only its own kind's tasks.
//!
//! A task's wait counts every node of the published state (the manager
//! always, `mustAck` every other node too) plus one for the commit. At
//! the commit the time left is the ack timeout less the time the commit
//! took: none left answers `false` at once; otherwise the wait counts down
//! on each node's ack and answers `true` when it ends with no node
//! reporting a failure (`false` when one did), or `false` when its
//! deadline passes first (`onAckTimeout`). The local node acks once it
//! applied the state, as the Java's `localNodeAckEvent` does after the
//! publication completes. A task that failed before its state committed
//! is answered once, with its failure; once committed, only its acks or
//! its deadline answer it, as the Java only logs a publication that
//! fails after its commit. A batch that changed nothing answers `true` at
//! once.
//!
//! Waits are kept by id, with the ids each published version carries and
//! the deadlines in order, so each ack costs the waits it counts down.
//! The tasks still queued and their sources' bytes are counted for the
//! throttler and the queue's byte budget.

use std::collections::{BTreeSet, HashMap};

use super::effects::{Effect, MappingFailure};
use crate::service::TaskFailure;

/// One acknowledged task's call, waiting for its batch's publication or
/// for its nodes' acks.
struct Wait<C> {
    call: C,
    ack_timeout_ms: u64,
    /// Whether its task ran in a batch (`onBeginProcessing`).
    ran: bool,
    /// The source's bytes while the task is queued.
    bytes: usize,
    /// The published state's version, once its batch publishes.
    version: Option<i64>,
    /// Acks still owed, the commit's included.
    remaining: usize,
    /// Whether a node reported a failure (`lastFailure`).
    failed: bool,
    /// When `onAckTimeout` answers, once committed.
    deadline_ms: Option<u64>,
}

/// The acknowledged tasks of one kind in the leader's queue and
/// publication, answered with failures of type `F`.
pub(super) struct Acks<C, F> {
    /// The answer's effect.
    answer: fn(C, Result<bool, F>) -> Effect<C>,
    next_id: u64,
    // ALLOC: one wait per acknowledged task queued or published; the
    // leader refuses a task once the waits reach the task queue's bound.
    waits: HashMap<u64, Wait<C>>,
    // ALLOC: one entry per published wait, by version then id.
    published: BTreeSet<(i64, u64)>,
    // ALLOC: one entry per committed wait, by deadline then id.
    deadlines: BTreeSet<(u64, u64)>,
    /// Waits whose task is still queued.
    queued: usize,
    /// The sources' bytes of the tasks still queued.
    queued_bytes: usize,
}

impl<C, F> Acks<C, F> {
    /// An empty book answering with `answer`.
    fn new(answer: fn(C, Result<bool, F>) -> Effect<C>) -> Self {
        Self {
            answer,
            next_id: 0,
            waits: HashMap::new(),
            published: BTreeSet::new(),
            deadlines: BTreeSet::new(),
            queued: 0,
            queued_bytes: 0,
        }
    }

    /// Keeps `call` for a task about to be queued with a source of
    /// `bytes`; the id names it in the task.
    pub(super) fn add(&mut self, call: C, ack_timeout_ms: u64, bytes: usize) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.queued = self.queued.saturating_add(1);
        self.queued_bytes = self.queued_bytes.saturating_add(bytes);
        let wait = Wait {
            call,
            ack_timeout_ms,
            ran: false,
            bytes,
            version: None,
            remaining: 0,
            failed: false,
            deadline_ms: None,
        };
        self.waits.insert(id, wait);
        id
    }

    /// The waits kept, queued or published.
    pub(super) fn len(&self) -> usize {
        self.waits.len()
    }

    /// The waits whose task is still queued.
    pub(super) fn queued(&self) -> usize {
        self.queued
    }

    /// The sources' bytes of the tasks still queued.
    pub(super) fn queued_bytes(&self) -> usize {
        self.queued_bytes
    }

    /// The tasks `ids` ran in a batch: no longer queued.
    pub(super) fn ran(&mut self, ids: &[u64]) {
        for id in ids {
            if let Some(wait) = self.waits.get_mut(id).filter(|w| !w.ran) {
                wait.ran = true;
                self.queued = self.queued.saturating_sub(1);
                self.queued_bytes = self
                    .queued_bytes
                    .saturating_sub(std::mem::take(&mut wait.bytes));
            }
        }
    }

    fn take(&mut self, id: u64) -> Option<Wait<C>> {
        let wait = self.waits.remove(&id)?;
        if !wait.ran {
            self.queued = self.queued.saturating_sub(1);
            self.queued_bytes = self.queued_bytes.saturating_sub(wait.bytes);
        }
        if let Some(version) = wait.version {
            self.published.remove(&(version, id));
        }
        if let Some(deadline) = wait.deadline_ms {
            self.deadlines.remove(&(deadline, id));
        }
        Some(wait)
    }

    /// The task failed: answered with its failure, unless already
    /// answered or its state committed, when its acks decide.
    pub(super) fn fail(&mut self, id: u64, failure: F, effects: &mut Effects<C>) {
        if self.waits.get(&id).is_some_and(|w| w.deadline_ms.is_some()) {
            return;
        }
        if let Some(wait) = self.take(id) {
            effects.push_back((self.answer)(wait.call, Err(failure)));
        }
    }

    /// The task succeeded. Published, its acks decide; in a batch that
    /// changed nothing it is answered `true` at once.
    pub(super) fn succeeded(&mut self, id: u64, effects: &mut Effects<C>) {
        if self.waits.get(&id).is_some_and(|w| w.version.is_some()) {
            return;
        }
        self.answer(id, true, effects);
    }

    fn answer(&mut self, id: u64, acknowledged: bool, effects: &mut Effects<C>) {
        if let Some(wait) = self.take(id) {
            effects.push_back((self.answer)(wait.call, Ok(acknowledged)));
        }
    }

    /// The tasks `ids` changed the state published as `version`, to
    /// `nodes` nodes.
    pub(super) fn publishing(&mut self, ids: &[u64], version: i64, nodes: usize) {
        for &id in ids {
            if let Some(wait) = self.waits.get_mut(&id) {
                wait.version = Some(version);
                wait.remaining = nodes.saturating_add(1);
                self.published.insert((version, id));
            }
        }
    }

    /// The ids of the waits published as `version`.
    fn of_version(&self, version: i64) -> Vec<u64> {
        // ALLOC: one id per wait of the version, at most one batch.
        self.published
            .range((version, 0)..=(version, u64::MAX))
            .map(|&(_, id)| id)
            .collect()
    }

    /// `onCommit`, `commit_ms` after the publication started.
    pub(super) fn committed(
        &mut self,
        version: i64,
        commit_ms: u64,
        now_ms: u64,
        effects: &mut Effects<C>,
    ) {
        for id in self.of_version(version) {
            let Some(wait) = self.waits.get_mut(&id).filter(|w| w.deadline_ms.is_none()) else {
                continue;
            };
            let left = wait.ack_timeout_ms.saturating_sub(commit_ms);
            if left == 0 {
                self.answer(id, false, effects);
            } else {
                let deadline = now_ms.saturating_add(left);
                wait.deadline_ms = Some(deadline);
                self.deadlines.insert((deadline, id));
                self.count_down(id, false, effects);
            }
        }
    }

    /// `onNodeAck`: a node applied the state at `version`, or failed to.
    pub(super) fn node_ack(&mut self, version: i64, failed: bool, effects: &mut Effects<C>) {
        for id in self.of_version(version) {
            self.count_down(id, failed, effects);
        }
    }

    fn count_down(&mut self, id: u64, failed: bool, effects: &mut Effects<C>) {
        let Some(wait) = self.waits.get_mut(&id) else {
            return;
        };
        wait.failed |= failed;
        wait.remaining = wait.remaining.saturating_sub(1);
        if wait.remaining == 0 {
            let acknowledged = !wait.failed;
            self.answer(id, acknowledged, effects);
        }
    }

    /// Waits past their deadline answer `false` (`onAckTimeout`).
    pub(super) fn expire(&mut self, now_ms: u64, effects: &mut Effects<C>) {
        while let Some(&(deadline, id)) = self.deadlines.first() {
            if deadline > now_ms {
                return;
            }
            self.answer(id, false, effects);
        }
    }

    /// The earliest ack deadline.
    pub(super) fn next_deadline_ms(&self) -> Option<u64> {
        self.deadlines.first().map(|&(deadline, _)| deadline)
    }

    /// The leader stopped leading: committed waits answer `false`, as
    /// their timers would with no more acks to come; the others are
    /// failed with their tasks.
    pub(super) fn stop(&mut self, effects: &mut Effects<C>) {
        while let Some(&(_, id)) = self.deadlines.first() {
            self.answer(id, false, effects);
        }
    }
}

/// The books of the acknowledged kinds, fed the publications' events
/// together.
pub(super) struct Books<C> {
    /// Mapping updates, answered with [`Effect::MappingAnswer`].
    pub(super) mapping: Acks<C, MappingFailure>,
    /// Metadata tasks, answered with [`Effect::AdminAnswer`].
    pub(super) admin: Acks<C, TaskFailure>,
}

impl<C> Default for Books<C> {
    fn default() -> Self {
        Self {
            mapping: Acks::new(|call, result| Effect::MappingAnswer { call, result }),
            admin: Acks::new(|call, result| Effect::AdminAnswer { call, result }),
        }
    }
}

impl<C> Books<C> {
    /// The waits kept in both books: the leader refuses an acknowledged
    /// task once they reach the task queue's bound.
    pub(super) fn len(&self) -> usize {
        self.mapping.len().saturating_add(self.admin.len())
    }

    /// [`Acks::committed`] in each book.
    pub(super) fn committed(
        &mut self,
        version: i64,
        commit_ms: u64,
        now_ms: u64,
        effects: &mut Effects<C>,
    ) {
        self.mapping.committed(version, commit_ms, now_ms, effects);
        self.admin.committed(version, commit_ms, now_ms, effects);
    }

    /// [`Acks::node_ack`] in each book.
    pub(super) fn node_ack(&mut self, version: i64, failed: bool, effects: &mut Effects<C>) {
        self.mapping.node_ack(version, failed, effects);
        self.admin.node_ack(version, failed, effects);
    }

    /// [`Acks::expire`] in each book.
    pub(super) fn expire(&mut self, now_ms: u64, effects: &mut Effects<C>) {
        self.mapping.expire(now_ms, effects);
        self.admin.expire(now_ms, effects);
    }

    /// The earliest ack deadline of either book.
    pub(super) fn next_deadline_ms(&self) -> Option<u64> {
        [
            self.mapping.next_deadline_ms(),
            self.admin.next_deadline_ms(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// [`Acks::stop`] in each book.
    pub(super) fn stop(&mut self, effects: &mut Effects<C>) {
        self.mapping.stop(effects);
        self.admin.stop(effects);
    }
}

type Effects<C> = std::collections::VecDeque<Effect<C>>;
