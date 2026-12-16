//! docs/specs/host-loss-writes AC-2, AC-4: a forward that sent nothing is
//! marked so the write hold may place it again; one that may have been
//! sent is not.

use super::*;
use oss_node::departed::Departed;
use oss_transport::client::CallError;

/// The marks a forward that reached no one ends with.
const MARKS: [&str; 2] = ["[serverless:refused]", "[serverless:unreached]"];

fn answer(fail: fn() -> ForwardError, departed: &Arc<Departed>) -> ItemResult {
    let ops = [op(Kind::Index, false, b"{}")];
    let ids = ["1"];
    let group = planned(&ops, &ids);
    let f = fake(Answer::Fail(fail));
    let routes = ClusterRoutes::new(Indexes, Fixed(fleet().into()), Sender(f), "n1")
        .with_departed(Arc::clone(departed));
    routes.forward("n2", &info(), 0, &group).remove(0)
}

#[test]
fn only_a_forward_that_sent_nothing_is_marked_as_reaching_no_one() {
    for (fail, marked) in [
        (
            (|| ForwardError::Failed(CallError::Refused)) as fn() -> ForwardError,
            true,
        ),
        (|| ForwardError::Failed(CallError::Unreached), true),
        (|| ForwardError::Failed(CallError::Busy), false),
        (|| ForwardError::Failed(CallError::Timeout), false),
        (
            || ForwardError::Failed(CallError::Io(std::io::ErrorKind::ConnectionReset)),
            false,
        ),
        (|| ForwardError::BadAnswer, false),
    ] {
        let ItemResult::Failed { status, error } = answer(fail, &Arc::default()) else {
            panic!("a failed forward fails its items");
        };
        assert_eq!(status, 503, "{}", error.reason());
        let ends = MARKS.iter().any(|m| error.reason().ends_with(m));
        assert_eq!(ends, marked, "{}", error.reason());
    }
}

/// An owner whose lease ran out by this node's clock is answered as gone,
/// so the hold places the group again, but its process is not marked
/// departed (a renewal under the same id brings it back); a lease no longer
/// held is marked, as before.
#[test]
fn a_lapsed_owner_is_answered_as_gone_and_not_marked_departed() {
    for (fail, marked) in [
        ((|| ForwardError::Lapsed) as fn() -> ForwardError, false),
        (|| ForwardError::NoPeer, true),
    ] {
        let departed = Arc::new(Departed::default());
        let result = answer(fail, &departed);
        assert!(
            matches!(&result, ItemResult::Failed { status: 503, error }
                if error.kind() == oss_node::cluster_owner::OWNER_GONE),
            "{result:?}"
        );
        assert_eq!(departed.is("n2", "eph"), marked);
    }
}
