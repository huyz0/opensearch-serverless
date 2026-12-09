//! Unit tests (`#[cfg(test)]`): every wire failure maps to the refusal the
//! replica gave, `Off` and `Starting` to a peer error, and a lease to the
//! process it names.

use super::*;
use oss_writer::log::quorum::Peers;

#[test]
fn every_wire_failure_is_the_refusal_the_replica_gave() {
    let pairs = [
        (
            LogFailure::Fenced {
                floor: Some(3),
                highest: Some(5),
            },
            Refusal::Fenced {
                floor: Some(3),
                highest: Some(5),
            },
        ),
        (LogFailure::WrongIncarnation, Refusal::WrongIncarnation),
        (
            LogFailure::Gap { last: Some(7) },
            Refusal::Gap { last: Some(7) },
        ),
        (LogFailure::Gap { last: None }, Refusal::Gap { last: None }),
        (LogFailure::Mismatch, Refusal::Mismatch),
        (LogFailure::NotSealed, Refusal::NotSealed),
        (
            LogFailure::Trimmed { trim: 4 },
            Refusal::Trimmed { trim: 4 },
        ),
        (
            LogFailure::BelowStart { start: 2 },
            Refusal::BelowStart { start: 2 },
        ),
        (LogFailure::TooLarge, Refusal::TooLarge),
        (LogFailure::Full, Refusal::Full),
        (LogFailure::Invalid, Refusal::Invalid),
        (LogFailure::Corrupt, Refusal::Corrupt),
        (LogFailure::Broken, Refusal::Broken),
    ];
    for (failure, want) in pairs {
        let answer = answer_of(RunResponse {
            through: Some(1),
            failure: Some(failure.clone()),
        });
        assert_eq!(
            answer,
            Ok(RunAnswer {
                through: Some(1),
                refusal: Some(want)
            }),
            "{failure:?}"
        );
    }
    let ok = answer_of(RunResponse {
        through: Some(9),
        failure: None,
    });
    assert_eq!(
        ok,
        Ok(RunAnswer {
            through: Some(9),
            refusal: None
        })
    );
}

#[test]
fn a_replica_running_no_journal_is_a_peer_error() {
    for (failure, want) in [
        (LogFailure::Off, PeerError::Off),
        (LogFailure::Starting, PeerError::Starting),
    ] {
        let answer = answer_of(RunResponse {
            through: None,
            failure: Some(failure),
        });
        assert_eq!(answer, Err(want));
    }
}

#[test]
fn a_lease_names_its_process_when_its_address_parses() {
    let mut lease = NodeLease::new("n2", "e2", "127.0.0.1:9300", 0);
    assert_eq!(
        PeerProcess::of(&lease),
        Some(PeerProcess {
            node_id: "n2".into(),
            ephemeral_id: "e2".into(),
            address: "127.0.0.1:9300".parse().unwrap(),
        })
    );
    lease.address = "nowhere".into();
    assert_eq!(PeerProcess::of(&lease), None);
}

struct Fixed(std::sync::Mutex<Vec<NodeLease>>);

impl crate::push_link::Leases for Fixed {
    fn current(&self) -> Arc<[NodeLease]> {
        self.0.lock().unwrap().clone().into()
    }
}

fn replica(id: &str, zone: Option<&str>, quorum: bool, expires: i64) -> NodeLease {
    let mut lease = NodeLease::new(id, &format!("{id}-e"), "127.0.0.1:9300", expires);
    lease.set_zone(zone.map(str::to_owned));
    lease.quorum = quorum;
    lease
}

#[test]
fn peers_are_live_flagged_zoned_replicas_other_than_this_node() {
    let leases = Arc::new(Fixed(std::sync::Mutex::new(vec![
        replica("w", Some("a"), true, 100),
        replica("b1", Some("b"), true, 100),
        replica("b2", Some("b"), false, 100),
        replica("c1", Some("c"), true, 10),
        replica("c2", None, true, 100),
        replica("d1", Some("d"), true, 100),
        {
            let mut revoked = replica("e1", Some("e"), true, 100);
            revoked.revoked = true;
            revoked
        },
    ])));
    let clock: LeaseClock = Arc::new(|| 50);
    let peers = LeasePeers::new("w", leases.clone(), Arc::clone(&clock));
    assert_eq!(peers.own_zone().as_deref(), Some("a"));
    let ids: Vec<String> = peers.candidates().into_iter().map(|c| c.node_id).collect();
    assert_eq!(
        ids,
        ["b1", "d1"],
        "unflagged, expired, revoked, zoneless and self left out"
    );
    let process_of = LeasePeers::process_of(leases, clock);
    assert_eq!(
        process_of("b1").map(|p| p.ephemeral_id),
        Some("b1-e".into())
    );
    assert_eq!(process_of("c1"), None, "expired");
    assert_eq!(process_of("e1"), None, "revoked");
    assert_eq!(process_of("zz"), None);
}
