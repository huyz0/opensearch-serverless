//! Acknowledged tasks: a mapping update answers whether every node of
//! the state it published applied it within its ack timeout
//! (`ClusterManagerService.AckCountDownListener`).
//!
//! A task's wait counts every node of the published state (the manager
//! always, `mustAck` every other node too) plus one for the commit. At
//! the commit the time left is the ack timeout less the time the commit
//! took: none left answers `false` at once; otherwise the wait counts down
//! on each node's ack and answers `true` when it ends with no node
//! reporting a failure (`false` when one did), or `false` when its
//! deadline passes first (`onAckTimeout`). The local node acks once it
//! applied the state, as the Java's `localNodeAckEvent` does after the
//! publication completes. A task that failed is answered once, with its
//! failure; a batch that changed nothing answers `true` at once.

use super::effects::{Effect, MappingFailure};

/// One acknowledged task's call, waiting for its batch's publication or
/// for its nodes' acks.
struct Wait<C> {
    id: u64,
    call: C,
    ack_timeout_ms: u64,
    /// The published state's version, once its batch publishes.
    version: Option<i64>,
    /// Acks still owed, the commit's included.
    remaining: usize,
    /// Whether a node reported a failure (`lastFailure`).
    failed: bool,
    /// When `onAckTimeout` answers, once committed.
    deadline_ms: Option<u64>,
}

/// The acknowledged tasks of the leader's queue and publication.
pub(super) struct Acks<C> {
    next_id: u64,
    // ALLOC: one wait per acknowledged task queued or published, bounded
    // by the task queue's bound.
    waits: Vec<Wait<C>>,
}

impl<C> Default for Acks<C> {
    fn default() -> Self {
        Self {
            next_id: 0,
            waits: Vec::new(),
        }
    }
}

impl<C> Acks<C> {
    /// Keeps `call` for a task about to be queued; the id names it in the
    /// task.
    pub(super) fn add(&mut self, call: C, ack_timeout_ms: u64) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        self.waits.push(Wait {
            id,
            call,
            ack_timeout_ms,
            version: None,
            remaining: 0,
            failed: false,
            deadline_ms: None,
        });
        id
    }

    fn take(&mut self, id: u64) -> Option<Wait<C>> {
        let at = self.waits.iter().position(|w| w.id == id)?;
        Some(self.waits.swap_remove(at))
    }

    /// The task failed: answered with its failure, unless already
    /// answered.
    pub(super) fn fail(&mut self, id: u64, failure: MappingFailure, effects: &mut Effects<C>) {
        if let Some(wait) = self.take(id) {
            effects.push_back(Effect::MappingAnswer {
                call: wait.call,
                result: Err(failure),
            });
        }
    }

    /// The task succeeded. Published, its acks decide; in a batch that
    /// changed nothing it is answered `true` at once.
    pub(super) fn succeeded(&mut self, id: u64, effects: &mut Effects<C>) {
        if self.waits.iter().any(|w| w.id == id && w.version.is_some()) {
            return;
        }
        self.answer(id, true, effects);
    }

    fn answer(&mut self, id: u64, acknowledged: bool, effects: &mut Effects<C>) {
        if let Some(wait) = self.take(id) {
            effects.push_back(Effect::MappingAnswer {
                call: wait.call,
                result: Ok(acknowledged),
            });
        }
    }

    /// The tasks `ids` changed the state published as `version`, to
    /// `nodes` nodes.
    pub(super) fn publishing(&mut self, ids: &[u64], version: i64, nodes: usize) {
        for wait in self.waits.iter_mut().filter(|w| ids.contains(&w.id)) {
            wait.version = Some(version);
            wait.remaining = nodes.saturating_add(1);
        }
    }

    /// `onCommit`, `commit_ms` after the publication started.
    pub(super) fn committed(
        &mut self,
        version: i64,
        commit_ms: u64,
        now_ms: u64,
        effects: &mut Effects<C>,
    ) {
        let ids: Vec<(u64, u64)> = self
            .waits
            .iter()
            .filter(|w| w.version == Some(version) && w.deadline_ms.is_none())
            .map(|w| (w.id, w.ack_timeout_ms.saturating_sub(commit_ms)))
            .collect();
        for (id, left) in ids {
            if left == 0 {
                self.answer(id, false, effects);
            } else if let Some(wait) = self.waits.iter_mut().find(|w| w.id == id) {
                wait.deadline_ms = Some(now_ms.saturating_add(left));
                self.count_down(id, false, effects);
            }
        }
    }

    /// `onNodeAck`: a node applied the state at `version`, or failed to.
    pub(super) fn node_ack(&mut self, version: i64, failed: bool, effects: &mut Effects<C>) {
        let ids: Vec<u64> = self
            .waits
            .iter()
            .filter(|w| w.version == Some(version))
            .map(|w| w.id)
            .collect();
        for id in ids {
            self.count_down(id, failed, effects);
        }
    }

    fn count_down(&mut self, id: u64, failed: bool, effects: &mut Effects<C>) {
        let Some(wait) = self.waits.iter_mut().find(|w| w.id == id) else {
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
        let due: Vec<u64> = self
            .waits
            .iter()
            .filter(|w| w.deadline_ms.is_some_and(|d| now_ms >= d))
            .map(|w| w.id)
            .collect();
        for id in due {
            self.answer(id, false, effects);
        }
    }

    /// The earliest ack deadline.
    pub(super) fn next_deadline_ms(&self) -> Option<u64> {
        self.waits.iter().filter_map(|w| w.deadline_ms).min()
    }

    /// The leader stopped leading: committed waits answer `false`, as
    /// their timers would with no more acks to come; the others were
    /// failed with their tasks.
    pub(super) fn stop(&mut self, effects: &mut Effects<C>) {
        let ids: Vec<u64> = self
            .waits
            .iter()
            .filter(|w| w.deadline_ms.is_some())
            .map(|w| w.id)
            .collect();
        for id in ids {
            self.answer(id, false, effects);
        }
    }
}

type Effects<C> = std::collections::VecDeque<Effect<C>>;
