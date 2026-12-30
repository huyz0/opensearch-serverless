//! The elected manager's checks of every other node (`FollowersChecker`,
//! its sending half: the answering half is the follower's).
//!
//! Each node of the applied state but this one gets a checker, managers
//! first: a check goes out at once, and after each answer the next goes
//! out an interval later. A node fails when it cannot be reached, when it
//! answers that it is unhealthy, when its connection drops, or after the
//! retry count of other failures in a row; a failed node keeps no checker
//! and gets none again until it leaves the state, and the host removes it
//! (`node-left`).
//!
//! Sans-IO: the host sends each check with this manager's current term
//! (which holds while it leads: stepping down calls
//! [`FollowersChecker::clear`]) and the check time-out, reports exactly
//! one answer per check by its id, a time-out as [`CheckAnswer::Failed`],
//! and calls [`FollowersChecker::wake`] at
//! [`FollowersChecker::next_wake_ms`]. A check never answered would leave
//! its node unchecked. On [`CheckStep::Failed`], a host still leading
//! submits `node-left` at `IMMEDIATE`; the next publication starts with
//! [`FollowersChecker::faulty`] as its faulty nodes.

use oss_stock_cluster_state::nodes::DiscoveryNodes;
use oss_stock_coordination::is_cluster_manager_eligible;
use oss_stock_coordination::settings::CheckSettings;
use oss_transport::node::DiscoveryNode;

/// `NODE_LEFT_REASON_DISCONNECTED`.
pub const DISCONNECTED: &str = "disconnected";
/// `NODE_LEFT_REASON_HEALTHCHECK_FAIL`.
pub const HEALTH_CHECK_FAILED: &str = "health check failed";
/// `NODE_LEFT_REASON_FOLLOWER_CHECK_RETRY_FAIL`.
pub const RETRY_COUNT_EXCEEDED: &str = "followers check retry count exceeded";

/// The id of one check, unique for the checker's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CheckId(pub u64);

/// How a check ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckAnswer {
    /// The node answered.
    Ok,
    /// The node could not be reached (`ConnectTransportException`).
    Unreachable,
    /// The node answered that it is unhealthy
    /// (`NodeHealthCheckFailureException`).
    Unhealthy,
    /// Any other failure: a time-out or a refusal.
    Failed,
}

/// What the host does.
#[derive(Debug, Clone, PartialEq)]
pub enum CheckStep {
    /// Send `internal:coordination/fault_detection/follower_check` with
    /// this manager's term, waiting at most the check time-out.
    Send {
        /// The check, named again in its answer.
        id: CheckId,
        /// The node checked.
        to: Box<DiscoveryNode>,
    },
    /// Remove the node from the cluster with this reason.
    Failed {
        /// The failed node.
        node: Box<DiscoveryNode>,
        /// `disconnected`, `health check failed` or
        /// `followers check retry count exceeded`.
        reason: &'static str,
    },
}

/// One node's checker.
struct Checker {
    node: DiscoveryNode,
    failures: u32,
    /// The check in flight, or none while waiting for `wake_at`.
    in_flight: Option<CheckId>,
    wake_at: u64,
}

/// The checkers of the nodes this manager leads.
pub struct FollowersChecker {
    settings: CheckSettings,
    next_id: u64,
    // ALLOC: one entry per node of the applied state.
    checkers: Vec<Checker>,
    // ALLOC: one entry per failed node still in the applied state.
    faulty: Vec<DiscoveryNode>,
}

impl FollowersChecker {
    /// No node checked, with these settings.
    pub fn new(settings: CheckSettings) -> Self {
        Self {
            settings,
            next_id: 0,
            checkers: Vec::new(),
            faulty: Vec::new(),
        }
    }

    /// The interval and time-out changed (they are dynamic; the retry
    /// count is not, and keeps its value).
    pub fn set_settings(&mut self, settings: CheckSettings) {
        self.settings.interval = settings.interval;
        self.settings.timeout = settings.timeout;
    }

    /// The check time-out the host sends with.
    pub fn timeout_ms(&self) -> u64 {
        self.settings.timeout
    }

    /// The nodes of the applied state (`setCurrentNodes`): checkers of
    /// nodes no longer there stop, and so do their failures; each other
    /// node not checked and not failed gets a checker whose first check
    /// goes out now. Nodes are matched as the Java's are, by ephemeral id.
    pub fn set_nodes(&mut self, nodes: &DiscoveryNodes, local_id: &str) -> Vec<CheckStep> {
        let known = |ephemeral: &str| {
            nodes
                .nodes
                .iter()
                .map(|(_, n)| n)
                .any(|n| n.ephemeral_id == ephemeral)
        };
        self.checkers.retain(|c| known(&c.node.ephemeral_id));
        self.faulty.retain(|n| known(&n.ephemeral_id));
        let managers = nodes
            .nodes
            .iter()
            .map(|(_, n)| n)
            .filter(|n| is_cluster_manager_eligible(n));
        let others = nodes
            .nodes
            .iter()
            .map(|(_, n)| n)
            .filter(|n| !is_cluster_manager_eligible(n));
        let mut steps = Vec::new();
        for node in managers.chain(others) {
            let checked = self
                .checkers
                .iter()
                .any(|c| c.node.ephemeral_id == node.ephemeral_id);
            if node.id == local_id || checked || self.is_faulty(node) {
                continue;
            }
            let id = self.id();
            self.checkers.push(Checker {
                node: node.clone(),
                failures: 0,
                in_flight: Some(id),
                wake_at: 0,
            });
            steps.push(send(id, node));
        }
        steps
    }

    /// No node is checked any more (`clearCurrentNodes`), as this node
    /// stops leading.
    pub fn clear(&mut self) {
        self.checkers.clear();
        self.faulty.clear();
    }

    /// The answer to check `id` at `now_ms`. An answer to a check of a
    /// checker that stopped is ignored.
    pub fn answered(&mut self, id: CheckId, answer: CheckAnswer, now_ms: u64) -> Vec<CheckStep> {
        let Some(i) = self.checkers.iter().position(|c| c.in_flight == Some(id)) else {
            return Vec::new();
        };
        let retry_count = self.settings.retry_count;
        let checker = &mut self.checkers[i];
        checker.in_flight = None;
        let reason = match answer {
            CheckAnswer::Ok => {
                checker.failures = 0;
                None
            }
            CheckAnswer::Unreachable => Some(DISCONNECTED),
            CheckAnswer::Unhealthy => Some(HEALTH_CHECK_FAILED),
            CheckAnswer::Failed => {
                checker.failures = checker.failures.saturating_add(1);
                (checker.failures >= retry_count).then_some(RETRY_COUNT_EXCEEDED)
            }
        };
        if let Some(reason) = reason {
            return vec![self.fail(i, reason)];
        }
        let checker = &mut self.checkers[i];
        checker.wake_at = now_ms.saturating_add(self.settings.interval);
        Vec::new()
    }

    /// The node's connection dropped (`handleDisconnectedNode`): a node
    /// checked fails `disconnected`.
    pub fn disconnected(&mut self, node: &DiscoveryNode) -> Vec<CheckStep> {
        self.checkers
            .iter()
            .position(|c| c.node.ephemeral_id == node.ephemeral_id)
            .map(|i| vec![self.fail(i, DISCONNECTED)])
            .unwrap_or_default()
    }

    /// The checks due at `now_ms` go out.
    pub fn wake(&mut self, now_ms: u64) -> Vec<CheckStep> {
        let mut steps = Vec::new();
        for i in 0..self.checkers.len() {
            let due = {
                let c = &self.checkers[i];
                c.in_flight.is_none() && c.wake_at <= now_ms
            };
            if due {
                let id = self.id();
                let checker = &mut self.checkers[i];
                checker.in_flight = Some(id);
                steps.push(send(id, &checker.node));
            }
        }
        steps
    }

    /// When the next check is due, if any checker waits.
    pub fn next_wake_ms(&self) -> Option<u64> {
        self.checkers
            .iter()
            .filter(|c| c.in_flight.is_none())
            .map(|c| c.wake_at)
            .min()
    }

    /// The nodes failed and still in the applied state
    /// (`getFaultyNodes`), as a publication starts with them.
    pub fn faulty(&self) -> &[DiscoveryNode] {
        &self.faulty
    }

    /// The nodes checked or failed (`getKnownFollowers`).
    pub fn known(&self) -> Vec<&DiscoveryNode> {
        let checked = self.checkers.iter().map(|c| &c.node);
        checked.chain(self.faulty.iter()).collect()
    }

    fn is_faulty(&self, node: &DiscoveryNode) -> bool {
        self.faulty
            .iter()
            .any(|n| n.ephemeral_id == node.ephemeral_id)
    }

    /// Stops checker `i`, marks its node failed and reports it.
    fn fail(&mut self, i: usize, reason: &'static str) -> CheckStep {
        let checker = self.checkers.remove(i);
        // ALLOC: the failed node, one entry per node.
        self.faulty.push(checker.node.clone());
        CheckStep::Failed {
            node: Box::new(checker.node),
            reason,
        }
    }

    fn id(&mut self) -> CheckId {
        let id = CheckId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1);
        id
    }
}

fn send(id: CheckId, node: &DiscoveryNode) -> CheckStep {
    CheckStep::Send {
        id,
        to: Box::new(node.clone()),
    }
}
