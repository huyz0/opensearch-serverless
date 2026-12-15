//! docs/specs/zone-loss-takeover Z2, AC-5: a forward that sent nothing is
//! marked so the writer may place it again; one that may have been sent is
//! not.

use oss_node::forward::ForwardError;
use oss_node::writer::Routes;
use oss_transport::client::CallError;
use oss_writer::bulk::{ItemResult, Kind};

use super::{Answer, fake, fleet, info, op, planned, routes};

const MARK: &str = "[serverless:not_sent]";

fn reason(fail: fn() -> ForwardError) -> (u16, String) {
    let ops = [op(Kind::Index, false, b"{}")];
    let ids = ["1"];
    let group = planned(&ops, &ids);
    let f = fake(Answer::Fail(fail));
    let r = routes(fleet(), &f, "n1").forward("n2", &info(), 0, &group);
    match &r[0] {
        ItemResult::Failed { status, error } => (*status, error.reason().to_owned()),
        other => panic!("{other:?}"),
    }
}

#[test]
fn only_a_forward_that_sent_nothing_is_marked_not_sent() {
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
        let (status, why) = reason(fail);
        assert_eq!(status, 503, "{why}");
        assert_eq!(why.contains(MARK), marked, "{why}");
    }
}

/// An owner that refused an item with 503 marks its reason, since the wire
/// carries no status: the sender answers 503, which a client retries.
#[test]
fn an_owners_503_comes_back_as_503_not_500() {
    let ops = [op(Kind::Index, false, b"{}"), op(Kind::Index, false, b"{}")];
    let ids = ["1", "2"];
    let group = planned(&ops, &ids);
    let refused = |reason: &str| oss_transport::actions::write::BulkOutcome {
        id: "1".to_owned(),
        failure: Some(reason.to_owned()),
        ..Default::default()
    };
    let f = fake(Answer::Outcomes(vec![
        refused("fewer than 3 zones hold quorum log replicas [serverless:unavailable]"),
        refused("a mapping conflict"),
    ]));
    let r = routes(fleet(), &f, "n1").forward("n2", &info(), 0, &group);
    let statuses: Vec<u16> = r
        .iter()
        .map(|r| match r {
            ItemResult::Failed { status, .. } => *status,
            _ => 0,
        })
        .collect();
    assert_eq!(statuses, [503, 500]);
}

/// docs/specs/zone-loss-takeover Z5: an owner whose lease ran out by this
/// node's clock is answered as gone, so the group goes to the takeover, but
/// its process is not marked departed (a renewal under the same id brings
/// it back); a lease no longer held is marked, as before.
#[test]
fn a_lapsed_owner_is_answered_as_gone_and_not_marked_departed() {
    for (fail, marked) in [
        ((|| ForwardError::Lapsed) as fn() -> ForwardError, false),
        (|| ForwardError::NoPeer, true),
    ] {
        let ops = [op(Kind::Index, false, b"{}")];
        let ids = ["1"];
        let group = planned(&ops, &ids);
        let f = fake(Answer::Fail(fail));
        let departed = std::sync::Arc::new(oss_node::departed::Departed::default());
        let routes = super::ClusterRoutes::new(
            super::Indexes,
            super::Fixed(fleet().into()),
            super::Sender(std::sync::Arc::clone(&f)),
            "n1",
        )
        .with_departed(std::sync::Arc::clone(&departed));
        let r = routes.forward("n2", &info(), 0, &group);
        assert!(
            matches!(&r[0], ItemResult::Failed { status: 503, error, .. }
                if error.kind() == oss_node::cluster_owner::OWNER_GONE),
            "{:?}",
            r[0]
        );
        assert_eq!(departed.is("n2", "eph"), marked);
    }
}
