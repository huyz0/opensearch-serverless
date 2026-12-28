//! The follower's handlers one request at a time, driven directly: the
//! paths the simulation does not reach on its own.

// ARITH: small test times and counters.
#![allow(clippy::arithmetic_side_effects)]

use oss_stock_coordination::actions::{
    FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PEERS, START_JOIN, VALIDATE_JOIN,
};
use oss_stock_coordination::wire::{
    FollowerCheckRequest, JoinRequest, LeaderCheckRequest, PeersRequest, PeersResponse,
    Publication, Rejection, RejectionKind, StartJoinRequest, decode, encode, write_state_payload,
};
use oss_stock_coordination::{
    CallFailure, CallId, CoordinationSettings, Effect, Follower, Mode, RequestId,
};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::stream::TaskId;
use oss_transport::version::WireVersion;
use std::net::{IpAddr, Ipv4Addr};

use crate::sim::toy::{ToyApplier, ToyState};

pub(crate) fn node(name: &str, last: u8, manager: bool) -> DiscoveryNode {
    DiscoveryNode {
        name: name.into(),
        id: format!("{name}-id"),
        ephemeral_id: format!("{name}-eph"),
        host_name: name.into(),
        host_address: format!("10.0.0.{last}"),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)),
            host: format!("10.0.0.{last}"),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: if manager {
            vec![NodeRole::new("master", "m", false)]
        } else {
            vec![NodeRole::data()]
        },
        version: WireVersion::SHELL,
    }
}

pub(crate) fn follower() -> Follower<ToyApplier> {
    let mut follower = Follower::new(
        node("r1", 7, false),
        CoordinationSettings::default(),
        vec![node("m1", 1, true).address],
        ToyApplier::default(),
    );
    follower.start(0);
    follower
}

pub(crate) fn effects(follower: &mut Follower<ToyApplier>) -> Vec<Effect> {
    std::iter::from_fn(|| follower.poll()).collect()
}

/// Sends a request and returns its reply, with the other effects.
pub(crate) fn ask(
    follower: &mut Follower<ToyApplier>,
    action: &str,
    body: &[u8],
) -> (Result<Vec<u8>, Rejection>, Vec<Effect>) {
    follower.request(10, RequestId(1), action, body);
    let mut reply = None;
    let mut rest = Vec::new();
    for effect in effects(follower) {
        match effect {
            Effect::Reply {
                request: RequestId(1),
                result,
            } => reply = Some(result),
            other => rest.push(other),
        }
    }
    (reply.expect("a reply"), rest)
}

pub(crate) fn state(manager: Option<&str>, term: i64, version: i64, cluster: &str) -> ToyState {
    ToyState {
        term,
        version,
        uuid: format!("s{version}"),
        cluster_uuid: cluster.into(),
        cluster_uuid_committed: true,
        manager: manager.map(|m| format!("{m}-id")),
        nodes: vec![node("m1", 1, true), node("r1", 7, false)],
        unknown_custom: None,
    }
}

pub(crate) fn publish_body(state: &ToyState) -> Vec<u8> {
    let publication = Publication::full(&state.bytes());
    encode(1 << 20, |out| {
        write_state_payload(out, &TaskId::EMPTY, publication.payload())
    })
    .unwrap()
}

pub(crate) fn sends(effects: &[Effect], action: &str) -> Vec<(CallId, Vec<u8>)> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Send {
                call,
                action: a,
                body,
                ..
            } if *a == action => Some((*call, body.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_candidate_answers_peers_with_what_it_found_and_a_follower_with_its_manager() {
    let mut f = follower();
    let m1 = node("m1", 1, true);
    let started = effects(&mut f);
    assert!(started.contains(&Effect::Connect {
        address: m1.address.clone()
    }));
    f.connected(1, &m1.address, m1.clone());
    assert_eq!(sends(&effects(&mut f), REQUEST_PEERS).len(), 1);
    let m2 = node("m2", 2, true);
    let request = PeersRequest {
        parent: TaskId::EMPTY,
        source: m2.clone(),
        known_peers: vec![node("m3", 3, true)],
    };
    let body = encode(1 << 20, |o| request.write(o)).unwrap();
    let (reply, rest) = ask(&mut f, REQUEST_PEERS, &body);
    let response = decode(&reply.unwrap(), "x", PeersResponse::read).unwrap();
    assert_eq!(response.cluster_manager, None);
    assert_eq!(response.known_peers, vec![m1.clone()]);
    // The asking eligible node and the peers it names are probed.
    assert!(rest.contains(&Effect::Connect {
        address: m2.address.clone()
    }));
    assert!(rest.contains(&Effect::Connect {
        address: node("m3", 3, true).address
    }));
    // Once following, the manager is named and no peer is.
    let (accepted, _) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    );
    accepted.unwrap();
    assert_eq!(f.mode(), Some(Mode::Follower));
    let (reply, rest) = ask(&mut f, REQUEST_PEERS, &body);
    let response = decode(&reply.unwrap(), "x", PeersResponse::read).unwrap();
    assert_eq!(response.cluster_manager.unwrap().name, "m1");
    assert!(response.known_peers.is_empty() && rest.is_empty());
    assert_eq!(response.term, 1);
}

#[test]
fn a_start_join_votes_and_joins_once() {
    let mut f = follower();
    effects(&mut f);
    let m2 = node("m2", 2, true);
    let start = StartJoinRequest {
        parent: TaskId::EMPTY,
        source: m2.clone(),
        term: 5,
    };
    let body = encode(1 << 20, |o| start.write(o)).unwrap();
    let (reply, rest) = ask(&mut f, START_JOIN, &body);
    assert_eq!(reply.unwrap(), Vec::<u8>::new());
    let joins = sends(&rest, JOIN);
    assert_eq!(joins.len(), 1);
    let join = decode(&joins[0].1, "x", JoinRequest::read).unwrap();
    assert_eq!(join.minimum_term, 5);
    assert_eq!(join.join.as_ref().unwrap().target.name, "m2");
    assert!(f.join_pending());
    // The same term again is not a higher one.
    let (reply, _) = ask(&mut f, START_JOIN, &body);
    assert_eq!(
        reply.unwrap_err().message,
        "incoming term 5 not greater than current term 5"
    );
    // A failed join is forgotten, so the next round may send it again.
    f.answered(20, joins[0].0, Err(CallFailure::Disconnected));
    assert!(!f.join_pending());
    // A late answer to a call already settled is ignored.
    f.answered(21, joins[0].0, Ok(&[]));
    assert!(effects(&mut f).is_empty());
}

#[test]
fn join_validation_reads_the_plain_form_and_refuses_another_cluster() {
    let mut f = follower();
    effects(&mut f);
    let plain = |s: &ToyState| {
        encode(1 << 20, |o| {
            TaskId::EMPTY.write(o)?;
            o.bytes(&s.bytes())
        })
        .unwrap()
    };
    let (reply, _) = ask(&mut f, VALIDATE_JOIN, &plain(&state(Some("m1"), 1, 1, "c")));
    reply.unwrap();
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    )
    .0
    .unwrap();
    f.request(
        11,
        RequestId(2),
        oss_stock_coordination::actions::COMMIT_STATE,
        &encode(1 << 20, |o| {
            oss_stock_coordination::wire::ApplyCommitRequest {
                parent: TaskId::EMPTY,
                source: node("m1", 1, true),
                term: 1,
                version: 1,
            }
            .write(o)
        })
        .unwrap(),
    );
    assert!(effects(&mut f).iter().any(|e| matches!(
        e,
        Effect::Apply {
            manager_known: true,
            ..
        }
    )));
    let (reply, _) = ask(
        &mut f,
        VALIDATE_JOIN,
        &plain(&state(Some("m1"), 1, 1, "other")),
    );
    assert!(
        reply
            .unwrap_err()
            .message
            .contains("different cluster uuid other than local cluster uuid c")
    );
}

#[test]
fn a_publication_without_a_manager_or_from_itself_is_refused() {
    let mut f = follower();
    effects(&mut f);
    let (reply, _) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(None, 1, 1, "c")),
    );
    assert!(
        reply
            .unwrap_err()
            .message
            .contains("with no cluster-manager")
    );
    let (reply, _) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("r1"), 1, 1, "c")),
    );
    assert_eq!(
        reply.unwrap_err().message,
        "no longer leading this publication's term"
    );
    assert_eq!(f.accepted().version, 0);
}

#[test]
fn leader_checks_unknown_actions_and_unreadable_requests_are_refused() {
    let mut f = follower();
    effects(&mut f);
    let check = LeaderCheckRequest {
        parent: TaskId::EMPTY,
        sender: node("r2", 8, false),
    };
    let (reply, _) = ask(
        &mut f,
        LEADER_CHECK,
        &encode(1 << 20, |o| check.write(o)).unwrap(),
    );
    let rejection = reply.unwrap_err();
    assert_eq!(rejection.kind, RejectionKind::CoordinationState);
    assert!(
        rejection
            .message
            .contains("rejecting leader check from [r2]")
    );
    let (reply, _) = ask(&mut f, "internal:cluster/coordination/join", &[]);
    let rejection = reply.unwrap_err();
    assert_eq!(
        (rejection.kind, rejection.message.as_str()),
        (
            RejectionKind::CoordinationState,
            "join target is a follower"
        )
    );
    let (reply, _) = ask(&mut f, "internal:cluster/unknown", &[]);
    assert_eq!(
        reply.unwrap_err().message,
        "no handler for action [internal:cluster/unknown]"
    );
    let (reply, _) = ask(&mut f, FOLLOWER_CHECK, &[1, 2]);
    let rejection = reply.unwrap_err();
    assert_eq!(rejection.kind, RejectionKind::IllegalState);
    assert!(rejection.message.starts_with("failed to read the request"));
}

#[test]
fn discovery_drops_ineligible_unreachable_and_disconnected_peers() {
    let mut f = follower();
    let m1 = node("m1", 1, true);
    effects(&mut f);
    // A node that cannot be elected is not asked for peers, and its
    // connection is released.
    f.connected(1, &m1.address, node("d1", 1, false));
    assert_eq!(
        effects(&mut f),
        vec![Effect::Release {
            address: m1.address.clone()
        }]
    );
    // The next round probes again; a failed connection is dropped too.
    f.tick(1_000);
    assert!(effects(&mut f).contains(&Effect::Connect {
        address: m1.address.clone()
    }));
    f.connect_failed(1_001, &m1.address);
    f.tick(2_000);
    assert!(effects(&mut f).contains(&Effect::Connect {
        address: m1.address.clone()
    }));
    f.connected(2_001, &m1.address, m1.clone());
    let peers = sends(&effects(&mut f), REQUEST_PEERS);
    // A connected peer whose answer failed is asked again next round.
    f.answered(2_002, peers[0].0, Err(CallFailure::TimedOut));
    f.tick(3_000);
    assert_eq!(sends(&effects(&mut f), REQUEST_PEERS).len(), 1);
    // A dropped connection removes the peer at the next round, which then
    // probes the address afresh.
    f.disconnected(3_001, &m1);
    f.tick(4_000);
    let round = effects(&mut f);
    assert!(round.contains(&Effect::Release {
        address: m1.address.clone()
    }));
    assert!(round.contains(&Effect::Connect {
        address: m1.address.clone()
    }));
    // New seeds are probed from the next round.
    f.set_seeds(vec![node("m9", 9, true).address]);
    f.tick(5_000);
    assert!(effects(&mut f).contains(&Effect::Connect {
        address: node("m9", 9, true).address
    }));
    assert_eq!(f.local().name, "r1");
}

#[test]
fn a_peer_naming_another_manager_leads_to_that_one() {
    let mut f = follower();
    let m1 = node("m1", 1, true);
    let m2 = node("m2", 2, true);
    effects(&mut f);
    f.connected(1, &m1.address, m1.clone());
    let peers = sends(&effects(&mut f), REQUEST_PEERS);
    let answer = PeersResponse {
        cluster_manager: Some(m2.clone()),
        known_peers: vec![node("m3", 3, true)],
        term: 4,
    };
    let body = encode(1 << 20, |o| answer.write(o)).unwrap();
    f.answered(2, peers[0].0, Ok(&body));
    let rest = effects(&mut f);
    assert!(rest.contains(&Effect::Connect {
        address: m2.address.clone()
    }));
    assert!(rest.contains(&Effect::Connect {
        address: node("m3", 3, true).address
    }));
    assert!(sends(&rest, JOIN).is_empty(), "m1 is not the manager");
    f.connected(3, &m2.address, m2.clone());
    let peers = sends(&effects(&mut f), REQUEST_PEERS);
    let answer = PeersResponse {
        cluster_manager: Some(m2.clone()),
        known_peers: Vec::new(),
        term: 4,
    };
    let body = encode(1 << 20, |o| answer.write(o)).unwrap();
    f.answered(4, peers[0].0, Ok(&body));
    let joins = sends(&effects(&mut f), JOIN);
    assert_eq!(joins.len(), 1);
    let join = decode(&joins[0].1, "x", JoinRequest::read).unwrap();
    assert_eq!((join.minimum_term, join.join.unwrap().term), (4, 4));
    // The same answer again while the join is in flight sends nothing more.
    f.tick(1_000);
    let peers = sends(&effects(&mut f), REQUEST_PEERS);
    for (call, _) in peers {
        f.answered(1_001, call, Ok(&body));
    }
    assert!(sends(&effects(&mut f), JOIN).is_empty());
}

#[test]
fn leader_check_failures_follow_their_kind() {
    for (failure, fails_at_once) in [
        (CallFailure::Unhealthy, true),
        (CallFailure::Disconnected, true),
        (CallFailure::TimedOut, false),
        (
            CallFailure::Remote(Rejection::coordination("no".into())),
            false,
        ),
    ] {
        let mut f = follower();
        effects(&mut f);
        let (accepted, rest) = ask(
            &mut f,
            PUBLISH_STATE,
            &publish_body(&state(Some("m1"), 1, 1, "c")),
        );
        accepted.unwrap();
        // The first check goes out on becoming a follower.
        let checks = sends(&rest, LEADER_CHECK);
        assert_eq!(checks.len(), 1);
        f.answered(11, checks[0].0, Err(failure.clone()));
        assert_eq!(
            f.mode() == Some(Mode::Candidate),
            fails_at_once,
            "{failure:?}"
        );
    }
}

#[test]
fn a_follower_check_of_a_higher_term_makes_the_node_follow() {
    let mut f = follower();
    effects(&mut f);
    let check = FollowerCheckRequest {
        parent: TaskId::EMPTY,
        term: 3,
        sender: node("m1", 1, true),
    };
    let (reply, _) = ask(
        &mut f,
        FOLLOWER_CHECK,
        &encode(1 << 20, |o| check.write(o)).unwrap(),
    );
    reply.unwrap();
    assert_eq!(f.current_term(), 3);
    assert_eq!(f.leader().unwrap().name, "m1");
    assert_eq!(f.applier().applied.len(), 0);
}
