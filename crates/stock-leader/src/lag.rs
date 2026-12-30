//! The elected manager's lag detector (`LagDetector`): a node that has not
//! applied a published state a time-out after its publication completed
//! is lagging, and the host removes it (`node-left`, reason `lagging`).
//!
//! Each node of the publication but this one is tracked with the highest
//! state version it reported applied. When a publication completes, every
//! tracked node behind its version gets a check due a time-out later; at
//! that time a node still behind is reported. A node that leaves the
//! tracked set drops its checks, and one that comes back starts afresh,
//! as the Java's tracker identity does.
//!
//! Sans-IO: the host tracks each publication's nodes, reports the applied
//! version of each successful publish ack from another node, starts the
//! detector when a publication completes committed while it still leads,
//! and calls [`LagDetector::wake`] at [`LagDetector::next_wake_ms`]. A
//! node can be reported once per check due, as the Java's is; the host
//! submits `node-left` for each, which one batch removes once.

use oss_stock_cluster_state::nodes::DiscoveryNodes;
use oss_transport::node::DiscoveryNode;

/// A node found lagging.
#[derive(Debug, Clone, PartialEq)]
pub struct Lagging {
    /// The node.
    pub node: DiscoveryNode,
    /// The highest version it applied.
    pub applied: i64,
    /// The version whose publication completed a time-out ago.
    pub version: i64,
}

/// One tracked node.
struct Tracker {
    node: DiscoveryNode,
    applied: i64,
    /// Checks due, as (due at, version), in the order they were started.
    // ALLOC: at most the detector's limit per node.
    due: Vec<(u64, i64)>,
}

/// The applied versions of the nodes this manager publishes to.
pub struct LagDetector {
    timeout_ms: u64,
    limit: usize,
    // ALLOC: one tracker per node of the publication.
    trackers: Vec<Tracker>,
}

impl LagDetector {
    /// No node tracked; `timeout_ms` is `cluster.follower_lag.timeout`
    /// (90 s, at least 1 ms, dynamic), and each node keeps at most
    /// `limit` checks (at least two): past it the newest check takes the
    /// place of the last one, so a node behind always has a check for the
    /// newest version it missed, the one replaced reported later or not,
    /// while the earlier ones keep their times and find a node that stays
    /// behind however often states are published.
    pub fn new(timeout_ms: u64, limit: usize) -> Self {
        Self {
            timeout_ms: timeout_ms.max(1),
            limit: limit.max(2),
            trackers: Vec::new(),
        }
    }

    /// `cluster.follower_lag.timeout` changed: checks started from now on
    /// wait the new time-out.
    pub fn set_timeout(&mut self, timeout_ms: u64) {
        self.timeout_ms = timeout_ms.max(1);
    }

    /// The nodes of a starting publication (`setTrackedNodes`): trackers of
    /// nodes no longer there stop, new ones start at version 0; this node
    /// is not tracked. Nodes are matched by ephemeral id.
    pub fn set_tracked(&mut self, nodes: &DiscoveryNodes, local_id: &str) {
        // ALLOC: the publication's nodes, at most the cluster's.
        let nodes: Vec<&DiscoveryNode> = nodes
            .nodes
            .iter()
            .map(|(_, n)| n)
            .filter(|n| n.id != local_id)
            .collect();
        self.trackers
            .retain(|t| nodes.iter().any(|n| n.ephemeral_id == t.node.ephemeral_id));
        for node in nodes {
            if !self.tracks(node) {
                self.trackers.push(Tracker {
                    node: node.clone(),
                    applied: 0,
                    due: Vec::new(),
                });
            }
        }
    }

    /// No node is tracked any more (`clearTrackedNodes`).
    pub fn clear(&mut self) {
        self.trackers.clear();
    }

    /// `node` applied state `version` (`setAppliedVersion`): its applied
    /// version only grows, and checks it now meets are dropped. An
    /// untracked node is ignored.
    pub fn applied(&mut self, node: &DiscoveryNode, version: i64) {
        if let Some(t) = self.tracker(node) {
            t.applied = t.applied.max(version);
            let applied = t.applied;
            t.due.retain(|&(_, v)| v > applied);
        }
    }

    /// The publication of `version` completed at `now_ms`
    /// (`startLagDetector`): each tracked node behind it gets a check due
    /// a time-out later.
    pub fn start(&mut self, version: i64, now_ms: u64) {
        let at = now_ms.saturating_add(self.timeout_ms);
        for t in &mut self.trackers {
            if t.applied >= version {
                continue;
            }
            if t.due.len() < self.limit {
                t.due.push((at, version));
            } else if let Some(last) = t.due.last_mut() {
                *last = (at, version);
            }
        }
    }

    /// The checks due at `now_ms`: each node still behind a version whose
    /// check is due is lagging (`checkForLag`).
    pub fn wake(&mut self, now_ms: u64) -> Vec<Lagging> {
        let mut lagging = Vec::new();
        for t in &mut self.trackers {
            let (node, applied) = (&t.node, t.applied);
            t.due.retain(|&(at, version)| {
                if at > now_ms {
                    return true;
                }
                lagging.push(Lagging {
                    node: node.clone(),
                    applied,
                    version,
                });
                false
            });
        }
        lagging
    }

    /// When the next check is due, if any.
    pub fn next_wake_ms(&self) -> Option<u64> {
        self.trackers
            .iter()
            .flat_map(|t| t.due.iter().map(|&(at, _)| at))
            .min()
    }

    /// The nodes tracked (`getTrackedNodes`).
    pub fn tracked(&self) -> Vec<&DiscoveryNode> {
        self.trackers.iter().map(|t| &t.node).collect()
    }

    fn tracks(&self, node: &DiscoveryNode) -> bool {
        self.trackers
            .iter()
            .any(|t| t.node.ephemeral_id == node.ephemeral_id)
    }

    fn tracker(&mut self, node: &DiscoveryNode) -> Option<&mut Tracker> {
        self.trackers
            .iter_mut()
            .find(|t| t.node.ephemeral_id == node.ephemeral_id)
    }
}
