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
            zone: None,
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

// docs/specs/ebs-own-reopen AC-6
#[test]
fn a_peer_with_no_live_lease_asks_for_a_refresh_and_a_live_one_does_not() {
    let leases = Arc::new(Fixed(std::sync::Mutex::new(vec![
        replica("b1", Some("b"), true, 100),
        replica("c1", Some("c"), true, 10),
    ])));
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let ask = {
        let asked = Arc::clone(&asked);
        move || {
            asked.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    };
    let process_of = LeasePeers::process_of_asking(leases, Arc::new(|| 50), Box::new(ask));
    assert!(process_of("b1").is_some());
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 0, "live");
    assert_eq!(process_of("c1"), None, "expired in this view");
    assert_eq!(asked.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(process_of("zz"), None, "not in this view");
    assert_eq!(
        asked.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "a node the view does not list asks nothing"
    );
}

mod reads {
    use super::super::sealing::{replica_refusal, take_read};
    use super::*;
    use oss_mem::BudgetConfig;
    use oss_quorum_log::ReadEnd;
    use oss_transport::actions::quorum_log::{
        LogRead, LogReadEnd, LogReadResponse, MAX_READ_ANSWER_BYTES,
    };

    const ID: [u8; 16] = [3; 16];

    fn budget(transport: usize) -> MemoryBudget {
        MemoryBudget::new(
            &BudgetConfig::new(64 << 20)
                .with_pool(Pool::Transport, transport)
                .unwrap(),
        )
    }

    fn range(from: u64, to: u64) -> ReadRange<'static> {
        ReadRange {
            writer: "w",
            epoch: 1,
            from,
            to,
            max_bytes: 1 << 20,
            headers: false,
        }
    }

    fn reply(entries: Vec<(u64, &[u8])>, end: LogReadEnd) -> Vec<u8> {
        let answer = LogReadResponse(Ok(LogRead {
            incarnation: ID,
            entries,
            end,
        }));
        let mut bytes = Vec::new();
        answer
            .write(&mut Output::new(&mut bytes, 64 << 20))
            .unwrap();
        bytes
    }

    fn take(
        reply: &[u8],
        range: &ReadRange<'_>,
        incarnation: Option<[u8; 16]>,
    ) -> Result<Result<ReadAnswer, Refusal>, PeerError> {
        let mut out = b"old".to_vec();
        take_read(reply, range, incarnation, &budget(1 << 20), &mut out)
    }

    #[test]
    fn a_read_answer_fills_the_cleared_buffer_from_its_start() {
        let bytes = reply(vec![(4, b"four"), (5, b"five")], LogReadEnd::Lacks(6));
        let mut out = b"old".to_vec();
        let answer = take_read(&bytes, &range(4, 9), Some(ID), &budget(1 << 20), &mut out)
            .unwrap()
            .unwrap();
        assert_eq!(answer.entries, vec![(4, 0..4), (5, 4..8)]);
        assert_eq!(answer.end, ReadEnd::Lacks(6));
        assert_eq!(out, b"fourfive");
    }

    #[test]
    fn an_answer_no_replica_gives_for_the_range_is_a_peer_error() {
        let failed = |bytes: Vec<u8>, from, to, id| {
            matches!(
                take(&bytes, &range(from, to), id),
                Err(PeerError::Failed(_))
            )
        };
        let good = || reply(vec![(4, b"four")], LogReadEnd::More(5));
        assert!(!failed(good(), 4, 9, Some(ID)), "the well-formed answer");
        assert!(failed(good(), 3, 9, None), "not starting at from");
        assert!(failed(good(), 4, 9, Some([9; 16])), "another incarnation");
        assert!(
            failed(
                reply(vec![(4, b"a"), (6, b"b")], LogReadEnd::Done),
                4,
                6,
                None
            ),
            "a gap"
        );
        assert!(
            failed(
                reply(vec![(4, b"a"), (5, b"b")], LogReadEnd::Done),
                4,
                4,
                None
            ),
            "past to"
        );
        assert!(
            failed(reply(vec![(4, b"a")], LogReadEnd::Done), 4, 5, None),
            "done short of to"
        );
        assert!(
            failed(reply(vec![(4, b"a")], LogReadEnd::Lacks(7)), 4, 9, None),
            "lacks past the next"
        );
        assert!(
            failed(reply(vec![(4, b"a")], LogReadEnd::More(4)), 4, 9, None),
            "more at a returned ordinal"
        );
        assert!(
            failed(reply(vec![(4, b"a")], LogReadEnd::More(5)), 4, 4, None),
            "more past to"
        );
        assert!(
            !failed(reply(Vec::new(), LogReadEnd::Lacks(4)), 4, 9, None),
            "an epoch the replica lacks"
        );
        // Well formed, but larger than any replica answers.
        let half = vec![b'x'; MAX_READ_ANSWER_BYTES / 2];
        let huge = reply(vec![(4, &half), (5, &half)], LogReadEnd::Done);
        let mut out = Vec::new();
        let answer = take_read(&huge, &range(4, 5), None, &budget(64 << 20), &mut out);
        assert!(
            matches!(answer, Err(PeerError::Failed(_))),
            "past the largest answer"
        );
        assert!(failed(b"\x07".to_vec(), 4, 9, None), "undecodable");
    }

    #[test]
    fn entries_past_the_transport_pool_fail_and_leave_the_buffer() {
        let bytes = reply(vec![(0, b"zero"), (1, b"one")], LogReadEnd::Done);
        let mut out = b"old".to_vec();
        let answer = take_read(&bytes, &range(0, 1), None, &budget(4), &mut out);
        assert!(matches!(answer, Err(PeerError::Failed(_))), "{answer:?}");
        assert_eq!(out, b"old");
    }

    #[test]
    fn refusals_carry_through_and_a_starting_replica_is_a_peer_error() {
        let refused = |failure| {
            let mut bytes = Vec::new();
            LogReadResponse(Err(failure))
                .write(&mut Output::new(&mut bytes, 1 << 20))
                .unwrap();
            take(&bytes, &range(0, 1), None)
        };
        assert_eq!(refused(LogFailure::NotSealed), Ok(Err(Refusal::NotSealed)));
        assert_eq!(
            refused(LogFailure::Trimmed { trim: 2 }),
            Ok(Err(Refusal::Trimmed { trim: 2 }))
        );
        assert_eq!(refused(LogFailure::Starting), Err(PeerError::Starting));
        assert_eq!(refused(LogFailure::Off), Err(PeerError::Off));
        assert_eq!(
            replica_refusal(LogFailure::Starting),
            Err(PeerError::Starting)
        );
    }
}

// docs/specs/ebs-quorum-writer W5
#[test]
fn zones_with_no_advertised_replica_offer_their_live_nodes_after_the_flagged() {
    let leases = Arc::new(Fixed(std::sync::Mutex::new(vec![
        replica("w", Some("a"), true, 100),
        replica("a2", Some("a"), false, 100),
        replica("b1", Some("b"), true, 100),
        replica("b2", Some("b"), false, 100),
        replica("c1", Some("c"), false, 100),
        replica("c2", Some("c"), false, 10),
    ])));
    let peers = LeasePeers::new("w", leases.clone(), Arc::new(|| 50));
    let ids: Vec<String> = peers.candidates().into_iter().map(|c| c.node_id).collect();
    assert_eq!(
        ids,
        ["b1", "c1"],
        "zone c has no advertised replica: its live node is asked too, after"
    );
    leases.0.lock().unwrap()[4].quorum = true;
    let ids: Vec<String> = peers.candidates().into_iter().map(|c| c.node_id).collect();
    assert_eq!(ids, ["b1", "c1"], "two zones advertised: the flagged only");
    leases.0.lock().unwrap()[2].quorum = false;
    let ids: Vec<String> = peers.candidates().into_iter().map(|c| c.node_id).collect();
    assert_eq!(
        ids,
        ["c1", "b1", "b2"],
        "own zone's unflagged node is not offered"
    );
}

// docs/specs/ebs-quorum-writer W5
#[test]
fn a_restarted_peer_is_its_newest_process_while_the_old_lease_still_runs() {
    let old = replica("c1", Some("c"), true, 80);
    let mut new = NodeLease::new("c1", "c1-new", "127.0.0.1:9300", 100);
    new.set_zone(Some("c".to_owned()));
    new.quorum = true;
    let leases = Arc::new(Fixed(std::sync::Mutex::new(vec![old, new])));
    let process_of = LeasePeers::process_of(leases, Arc::new(|| 50));
    assert_eq!(
        process_of("c1").map(|p| p.ephemeral_id),
        Some("c1-new".into()),
        "the old process's lease, listed first, has not run out yet"
    );
}

// docs/specs/ebs-quorum-writer W5
#[test]
fn a_lease_read_past_the_view_names_the_restarted_process() {
    let leases = Arc::new(Fixed(std::sync::Mutex::new(vec![replica(
        "c1",
        Some("c"),
        true,
        80,
    )])));
    let fresh = Arc::new(Fresh::default());
    let process_of =
        LeasePeers::process_of_fresh(leases, Arc::new(|| 50), Box::new(|| {}), Arc::clone(&fresh));
    assert_eq!(
        process_of("c1").map(|p| p.ephemeral_id),
        Some("c1-e".into())
    );
    let mut new = NodeLease::new("c1", "c1-new", "127.0.0.1:9300", 100);
    new.set_zone(Some("c".to_owned()));
    fresh.put(new);
    assert_eq!(
        process_of("c1").map(|p| p.ephemeral_id),
        Some("c1-new".into()),
        "the lease read past the view expires later"
    );
    fresh.put(NodeLease::new("c1", "c1-gone", "127.0.0.1:9300", 10));
    assert_eq!(
        process_of("c1").map(|p| p.ephemeral_id),
        Some("c1-e".into()),
        "a read lease that ran out names nothing"
    );
}

// docs/specs/ebs-quorum-writer W5
#[test]
fn another_process_at_a_peers_address_says_the_lease_view_is_stale() {
    assert!(view_is_stale(&CallError::WrongPeer(
        "another process answers at the lease's address"
    )));
    assert!(view_is_stale(&CallError::OtherVersion(
        oss_transport::version::WireVersion::MIN_COMPAT
    )));
    assert!(!view_is_stale(&CallError::TooLarge));
}

// docs/specs/ebs-drain-quorum AC-2
#[test]
fn a_draining_node_is_no_candidate_flagged_or_not() {
    let draining = |mut lease: NodeLease| {
        lease.drain = Some(oss_format::DrainPhase::Evacuating);
        lease
    };
    let leases = Arc::new(Fixed(std::sync::Mutex::new(vec![
        replica("w", Some("a"), true, 100),
        draining(replica("b1", Some("b"), true, 100)),
        replica("b2", Some("b"), true, 100),
        replica("c1", Some("c"), true, 100),
        // Alone in its zone and unflagged: the fallback must not offer it.
        draining(replica("d1", Some("d"), false, 100)),
    ])));
    let peers = LeasePeers::new("w", leases.clone(), Arc::new(|| 50));
    let ids: Vec<String> = peers.candidates().into_iter().map(|c| c.node_id).collect();
    assert_eq!(ids, ["b2", "c1"]);
    leases.0.lock().unwrap()[3].quorum = false;
    let ids: Vec<String> = peers.candidates().into_iter().map(|c| c.node_id).collect();
    assert_eq!(ids, ["b2", "c1"], "c1 from the fallback, d1 never");
    leases.0.lock().unwrap()[1].drain = Some(oss_format::DrainPhase::Drained);
    leases.0.lock().unwrap()[2].drain = Some(oss_format::DrainPhase::Drained);
    let ids: Vec<String> = peers.candidates().into_iter().map(|c| c.node_id).collect();
    assert_eq!(ids, ["c1"], "a drained node neither");
}

// docs/specs/ebs-drain-quorum AC-2 (review: a draining remaining peer)
#[test]
fn listed_answers_as_candidates_and_a_draining_node_keeps_its_zone() {
    let leases = Arc::new(Fixed(std::sync::Mutex::new(vec![
        replica("w", Some("a"), true, 100),
        {
            let mut d = replica("b1", Some("b"), true, 100);
            d.drain = Some(oss_format::DrainPhase::Evacuating);
            d
        },
        replica("b2", Some("b"), true, 100),
        replica("c1", Some("c"), false, 100),
        replica("c2", Some("c"), true, 10),
    ])));
    let peers = LeasePeers::new("w", leases.clone(), Arc::new(|| 50));
    let ids: Vec<String> = peers.candidates().into_iter().map(|c| c.node_id).collect();
    assert_eq!(ids, ["b2", "c1"]);
    for (pair, want) in [
        (["b1", "b2"], [false, true]),
        (["c1", "c2"], [true, false]),
        (["w", "zz"], [false, false]),
    ] {
        assert_eq!(peers.listed(pair), want, "{pair:?}");
    }
    assert_eq!(peers.zone_of("b1").as_deref(), Some("b"), "draining, live");
    assert_eq!(peers.zone_of("c2"), None, "expired");
    leases.0.lock().unwrap()[4].expires_at_millis = 100;
    assert_eq!(
        peers.listed(["c1", "c2"]),
        [false, true],
        "c flagged: no fallback"
    );
}
