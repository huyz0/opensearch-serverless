//! What the simulation sees of quiet groups ([ADR 0909] P5): how many
//! messages were sent, and whether a quiet replica holds what was
//! committed.
//!
//! [ADR 0909]: ../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use super::cluster::{Event, Sim};
use crate::command::NodeId;

impl Sim {
    /// Messages sent so far, lost ones included.
    #[must_use]
    pub fn sent(&self) -> u64 {
        self.sent
    }

    /// Stalls replica `id` for `ticks`, as a paused process: nothing it is
    /// sent is handled, its clock does not tick and its disk reports
    /// nothing until then; all of it is handled when the pause ends.
    pub fn pause(&mut self, id: NodeId, ticks: u64) {
        self.paused.insert(id, self.now.saturating_add(ticks));
    }

    /// Tells replica `id` now, as a node does ahead of a call, that a
    /// caller could not reach `unreached` and told `place` members before it.
    pub fn tell_unreached(&mut self, id: NodeId, unreached: &[NodeId], place: u32) {
        self.step(
            id,
            crate::Input::LeaderUnreached {
                unreached: unreached.to_vec(),
                place,
            },
        );
    }

    /// When an event for a paused replica may be handled, if not now.
    pub(super) fn held(&self, event: &Event) -> Option<u64> {
        let node = match event {
            Event::Tick { node, .. }
            | Event::SyncDone { node, .. }
            | Event::SnapDone { node, .. }
            | Event::Request { node, .. } => *node,
            Event::Deliver { to, .. } => *to,
            Event::Restart { .. } | Event::Reply { .. } => return None,
        };
        self.paused.get(&node).copied().filter(|at| *at > self.now)
    }

    /// The replicas that are up and quiet.
    #[must_use]
    pub fn quiet(&self) -> Vec<NodeId> {
        self.nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.raft.as_ref().is_some_and(crate::raft::Raft::quiet))
            .filter_map(|(i, _)| NodeId::try_from(i).ok())
            .collect()
    }

    /// Records a violation for every quiet replica of the newest term that
    /// has applied less than the highest commit known in that term and has
    /// no message on its way to it: it went to sleep behind, and nothing
    /// would wake it to catch up. A quiet
    /// replica of an older term is a deposed leader or its follower that
    /// has not heard of the new term yet; the first message wakes it.
    pub fn check_quiet(&mut self) {
        let rafts: Vec<&crate::raft::Raft> =
            self.nodes.iter().filter_map(|n| n.raft.as_ref()).collect();
        let term = rafts.iter().map(|r| r.term()).max().unwrap_or(0);
        let commit = rafts
            .iter()
            .filter(|r| r.term() == term)
            .map(|r| r.commit_index())
            .max()
            .unwrap_or(0);
        let mut found = Vec::new();
        for (i, n) in self.nodes.iter().enumerate() {
            let id = NodeId::try_from(i).unwrap_or(NodeId::MAX);
            let coming = self
                .queue
                .values()
                .any(|e| matches!(e, Event::Deliver { to, .. } if *to == id));
            if let Some(r) = n.raft.as_ref().filter(|r| r.quiet() && r.term() == term)
                && r.applied_index() < commit
                && !coming
            {
                found.push(format!(
                    "replica {i} is quiet at {} behind commit {commit} in term {term}",
                    r.applied_index()
                ));
            }
        }
        self.violations.extend(found);
    }
}
