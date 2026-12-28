//! What an eligible member answers a request it has no handler for while
//! it leads, and until it follows the manager it handed the role to: the
//! exception after which the Java sender waits for the next cluster state
//! and sends the request again, to the new manager.
//!
//! The Java retries differ by sender. A cluster-manager action forwarded
//! from another node (`TransportClusterManagerNodeAction`) is sent again
//! on a lost connection or a `NodeClosedException` only; a shard's
//! started or failed report (`ShardStateAction`) on a lost connection, a
//! `NotClusterManagerException` or a failed commit, not on a closed node.
//! Any other action answers `NodeClosedException` too, plugin actions
//! included, since no list of them is complete: one that is not a
//! cluster-manager action retries until its own timeout, as it would on a
//! closing Java node. At other times an unknown action is not found.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_stock_wire::cluster_shard::actions::{FAILURE, STARTED};
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::server::{Handler, Request, ServerConfig, Unknown};
use oss_transport::stream::Output;

/// `NodeClosedException`'s registry id.
const NODE_CLOSED: i32 = 9;
/// `NotClusterManagerException`'s registry id.
const NOT_CLUSTER_MANAGER: i32 = 144;

/// Answers the actions no other handler serves.
struct HandingOn {
    answering: Arc<AtomicBool>,
}

impl Handler for HandingOn {
    fn handle(&self, request: &Request<'_>, _: &mut Output<'_>) -> Result<(), RemoteException> {
        let answering = self.answering.load(Ordering::Acquire);
        if answering {
            oss_obs::info!(
                "stock cluster-manager handing on: a request sent to retry",
                action = request.action
            );
        }
        Err(answer(request.action, answering))
    }
}

/// The flag the driver sets while this node hands the role on; on an
/// `eligible` member, `server` answers the actions no handler serves by it.
pub(crate) fn handing_on(eligible: bool, server: &mut ServerConfig) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    if eligible {
        server.unknown = Some(Unknown(Arc::new(HandingOn {
            answering: Arc::clone(&flag),
        })));
    }
    flag
}

/// The exception `action` gets, as a manager handing the role on when
/// `answering`.
fn answer(action: &str, answering: bool) -> RemoteException {
    if !answering {
        return RemoteException::action_not_found(action);
    }
    let (id, message) = if action == STARTED || action == FAILURE {
        (
            NOT_CLUSTER_MANAGER,
            "this node is handing the cluster-manager role on",
        )
    } else {
        (
            NODE_CLOSED,
            "node closed: this node is handing the cluster-manager role on",
        )
    };
    RemoteException {
        kind: Some(ExceptionKind::OpenSearch(id)),
        // ALLOC: one message per refused request.
        message: Some(message.to_owned()),
        complete: true,
        ..RemoteException::default()
    }
}

#[cfg(test)]
mod tests {
    use oss_transport::exception::ids;

    use super::*;

    #[test]
    fn shard_reports_get_not_cluster_manager_and_the_rest_node_closed_while_answering() {
        for action in [STARTED, FAILURE] {
            let e = answer(action, true);
            assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(144)), "{action}");
            assert!(e.complete);
        }
        for action in [
            "cluster:monitor/health",
            "indices:admin/create",
            "cluster:admin/plugin/something",
        ] {
            let e = answer(action, true);
            assert_eq!(e.kind, Some(ExceptionKind::OpenSearch(9)), "{action}");
            assert_eq!(
                e.message.as_deref(),
                Some("node closed: this node is handing the cluster-manager role on")
            );
        }
    }

    #[test]
    fn only_an_eligible_member_answers_unknown_actions_itself() {
        let dir = super::super::tests::Scratch::new("handing-on");
        let member = super::super::tests::member(&dir);
        let mut config = ServerConfig::new(member.local(member.bind), "c", 1);
        let flag = handing_on(false, &mut config);
        assert!(config.unknown.is_none(), "not found, as the server answers");
        assert!(!flag.load(Ordering::Acquire));
        let flag = handing_on(true, &mut config);
        assert!(config.unknown.is_some());
        assert!(!flag.load(Ordering::Acquire), "not until it leads");
    }

    #[test]
    fn an_unknown_action_is_not_found_while_not_answering() {
        for action in [STARTED, "cluster:monitor/health"] {
            let e = answer(action, false);
            assert_eq!(
                e.kind,
                Some(ExceptionKind::OpenSearch(ids::ACTION_NOT_FOUND))
            );
        }
    }
}
