//! A cluster-manager-eligible node votes through the follower: each term
//! and accepted state is made durable before it is answered, a failed
//! write halts the follower, a restart takes up the durable term, and
//! pre-votes are answered.

use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, PUBLISH_STATE, REQUEST_PRE_VOTE, START_JOIN,
};
use oss_stock_coordination::state::Accepted;
use oss_stock_coordination::wire::{
    ApplyCommitRequest, FollowerCheckRequest, PreVoteRequest, PreVoteResponse, RejectionKind,
    StartJoinRequest, decode, encode, node_text,
};
use oss_stock_coordination::{CoordinationSettings, Effect, Follower, RequestId};
use oss_transport::node::DiscoveryNode;
use oss_transport::stream::TaskId;

use crate::follower::{ask, effects, follower, node, publish_body, sends, state};
use crate::sim::toy::ToyApplier;

fn start_join(source: &DiscoveryNode, term: i64) -> Vec<u8> {
    let request = StartJoinRequest {
        parent: TaskId::EMPTY,
        source: source.clone(),
        term,
    };
    encode(1 << 20, |o| request.write(o)).unwrap()
}

fn commit(term: i64, version: i64) -> Vec<u8> {
    let request = ApplyCommitRequest {
        parent: TaskId::EMPTY,
        source: node("m1", 1, true),
        term,
        version,
    };
    encode(1 << 20, |o| request.write(o)).unwrap()
}

fn pre_vote(source: &DiscoveryNode, term: i64) -> Vec<u8> {
    let request = PreVoteRequest {
        parent: TaskId::EMPTY,
        source: source.clone(),
        current_term: term,
    };
    encode(1 << 20, |o| request.write(o)).unwrap()
}

fn halted(effects: &[Effect]) -> Vec<String> {
    effects
        .iter()
        .filter_map(|e| match e {
            Effect::Halted { reason } => Some(reason.clone()),
            _ => None,
        })
        .collect()
}

#[test]
fn every_term_and_state_answered_was_stored_first() {
    let mut f = follower();
    effects(&mut f);
    ask(&mut f, START_JOIN, &start_join(&node("m2", 2, true), 2))
        .0
        .unwrap();
    // A publication of a later term moves the term, then is accepted.
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 3, 1, "c")),
    )
    .0
    .unwrap();
    f.request(10, RequestId(2), COMMIT_STATE, &commit(3, 1));
    let applied = effects(&mut f);
    assert!(applied.iter().any(|e| matches!(
        e,
        Effect::Apply {
            term: 3,
            version: 1,
            ..
        }
    )));
    assert_eq!(
        f.applier().stored,
        ["term 2", "term 3", "pending 3/1", "commit 3/1"]
    );
}

#[test]
fn a_failed_term_write_refuses_the_vote_and_halts() {
    let mut f = follower();
    effects(&mut f);
    f.applier_mut().fail_store = Some("writing manifest.st: disk full".into());
    let (reply, rest) = ask(&mut f, START_JOIN, &start_join(&node("m2", 2, true), 2));
    let refused = reply.unwrap_err();
    assert_eq!(refused.message, "writing manifest.st: disk full");
    assert!(sends(&rest, "internal:cluster/coordination/join").is_empty());
    assert_eq!(halted(&rest), ["writing manifest.st: disk full"]);
    assert_eq!(f.halted(), Some("writing manifest.st: disk full"));
    // Every later request is refused, the write never retried.
    f.applier_mut().fail_store = None;
    let (reply, rest) = ask(&mut f, START_JOIN, &start_join(&node("m2", 2, true), 3));
    let refused = reply.unwrap_err();
    assert_eq!(refused.kind, RejectionKind::IllegalState);
    assert_eq!(
        refused.message,
        "this node stopped coordinating: writing manifest.st: disk full"
    );
    assert!(halted(&rest).is_empty(), "reported once");
    assert!(f.applier().stored.is_empty());
    // Nothing is sent any more: no peer finding, no checks.
    f.tick(1_000_000);
    assert!(effects(&mut f).is_empty());
}

#[test]
fn a_failed_state_write_refuses_the_publication_and_discards_it() {
    let mut f = follower();
    effects(&mut f);
    // The term moves (stored) before the state fails.
    f.applier_mut().fail_store = None;
    ask(&mut f, START_JOIN, &start_join(&node("m1", 1, true), 1))
        .0
        .unwrap();
    f.applier_mut().fail_store = Some("writing index-x.st: EIO".into());
    let (reply, rest) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    );
    assert_eq!(reply.unwrap_err().message, "writing index-x.st: EIO");
    assert_eq!(halted(&rest), ["writing index-x.st: EIO"]);
    assert!(
        f.applier().last_seen.is_none(),
        "the pending state is dropped"
    );
}

#[test]
fn a_failed_term_write_from_a_check_or_a_publication_halts() {
    let mut f = follower();
    effects(&mut f);
    f.applier_mut().fail_store = Some("full".into());
    let check = FollowerCheckRequest {
        parent: TaskId::EMPTY,
        term: 4,
        sender: node("m1", 1, true),
    };
    let body = encode(1 << 20, |o| check.write(o)).unwrap();
    let (reply, rest) = ask(&mut f, FOLLOWER_CHECK, &body);
    assert_eq!(reply.unwrap_err().message, "full");
    assert_eq!(halted(&rest), ["full"]);

    let mut f = follower();
    effects(&mut f);
    f.applier_mut().fail_store = Some("full".into());
    let (reply, _) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 2, 1, "c")),
    );
    assert_eq!(reply.unwrap_err().message, "full");
    assert_eq!(f.current_term(), 2, "in memory only; nothing answers it");
    assert_eq!(f.halted(), Some("full"));
}

#[test]
fn a_failed_commit_write_applies_nothing() {
    let mut f = follower();
    effects(&mut f);
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    )
    .0
    .unwrap();
    f.applier_mut().fail_store = Some("full".into());
    let (reply, rest) = ask(&mut f, COMMIT_STATE, &commit(1, 1));
    assert_eq!(reply.unwrap_err().message, "full");
    assert!(!rest.iter().any(|e| matches!(e, Effect::Apply { .. })));
}

#[test]
fn a_restored_term_is_never_voted_in_again() {
    let mut f = Follower::new(
        node("r1", 7, true),
        CoordinationSettings::default(),
        vec![node("m1", 1, true).address],
        ToyApplier::default(),
    );
    f.restore(
        5,
        Accepted {
            term: 4,
            version: 9,
            cluster_uuid: "c".into(),
            cluster_uuid_committed: true,
            committed: false,
        },
    );
    f.start(0);
    effects(&mut f);
    let (reply, _) = ask(&mut f, START_JOIN, &start_join(&node("m2", 2, true), 5));
    assert_eq!(
        reply.unwrap_err().message,
        "incoming term 5 not greater than current term 5"
    );
    // The restored cluster UUID is committed: another cluster is refused.
    let (reply, _) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 6, 1, "other")),
    );
    assert!(
        reply
            .unwrap_err()
            .message
            .contains("different cluster uuid")
    );
    assert_eq!(f.accepted().version, 9);
}

#[test]
fn a_candidate_answers_pre_votes_with_its_terms() {
    let mut f = follower();
    effects(&mut f);
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 3, 7, "c")),
    )
    .0
    .unwrap();
    // While following m1, only m1 gets an answer.
    let m2 = node("m2", 2, true);
    let (reply, _) = ask(&mut f, REQUEST_PRE_VOTE, &pre_vote(&m2, 3));
    assert_eq!(
        reply.unwrap_err().message,
        "rejecting PreVoteRequest{sourceNode={m2}{m2-id}{m2-eph}{m2}{10.0.0.2:9300}{m}, \
         currentTerm=3} as there is already a leader"
    );
    let (reply, _) = ask(&mut f, REQUEST_PRE_VOTE, &pre_vote(&node("m1", 1, true), 3));
    let answer = decode(&reply.unwrap(), "answer", PreVoteResponse::read).unwrap();
    assert_eq!(
        answer,
        PreVoteResponse {
            current_term: 3,
            last_accepted_term: 3,
            last_accepted_version: 7,
        }
    );
    // A candidate answers anyone; a pre-vote moves no term.
    ask(&mut f, START_JOIN, &start_join(&m2, 4)).0.unwrap();
    let (reply, _) = ask(&mut f, REQUEST_PRE_VOTE, &pre_vote(&m2, 9));
    let answer = decode(&reply.unwrap(), "answer", PreVoteResponse::read).unwrap();
    assert_eq!(
        (
            answer.current_term,
            answer.last_accepted_term,
            answer.last_accepted_version
        ),
        (4, 3, 7)
    );
    assert_eq!(f.current_term(), 4);
}

/// An applier that keeps the trait's defaults: a member that never votes.
struct NeverVotes;

impl oss_stock_coordination::Applier for NeverVotes {
    fn read(
        &mut self,
        _: &oss_stock_coordination::wire::Publication,
    ) -> Result<oss_stock_coordination::StateSummary, oss_stock_coordination::wire::Rejection> {
        unreachable!()
    }
    fn validate_pending(&mut self) -> Result<(), oss_stock_coordination::wire::Rejection> {
        Ok(())
    }
    fn accept(&mut self) {}
    fn discard(&mut self) {}
    fn commit(&mut self, _: i64, _: i64) {}
    fn validate(
        &mut self,
        _: &[u8],
    ) -> Result<oss_stock_coordination::StateSummary, oss_stock_coordination::wire::Rejection> {
        unreachable!()
    }
}

#[test]
fn an_applier_that_never_votes_stores_nothing() {
    use oss_stock_coordination::Applier;
    let mut applier = NeverVotes;
    applier.store_term(3).unwrap();
    applier.store_pending().unwrap();
    applier.store_commit(3, 1).unwrap();
}

#[test]
fn a_halted_follower_ignores_every_later_event_and_never_wakes() {
    use oss_stock_coordination::actions::{JOIN, REQUEST_PEERS};
    use oss_stock_coordination::wire::PeersResponse;

    let mut f = follower();
    effects(&mut f);
    let m1 = node("m1", 1, true);
    f.connected(5, &m1.address, m1.clone());
    let peers = sends(&effects(&mut f), REQUEST_PEERS);
    assert_eq!(peers.len(), 1, "a peers request in flight");
    f.applier_mut().fail_store = Some("full".into());
    ask(&mut f, START_JOIN, &start_join(&node("m2", 2, true), 2))
        .0
        .unwrap_err();
    assert_eq!(f.next_wake(), None, "no wake, so the host does not spin");
    f.applier_mut().fail_store = None;
    // Unhalted, this answer would move the term and send a join to m1.
    let answer = PeersResponse {
        cluster_manager: Some(m1.clone()),
        known_peers: Vec::new(),
        term: 3,
    };
    let body = encode(1 << 20, |o| answer.write(o)).unwrap();
    f.answered(20, peers[0].0, Ok(&body));
    let m3 = node("m3", 3, true);
    f.connected(21, &m3.address, m3.clone());
    f.connect_failed(22, &node("m4", 4, true).address);
    f.disconnected(23, &m1);
    let after = effects(&mut f);
    assert!(sends(&after, JOIN).is_empty() && sends(&after, REQUEST_PEERS).is_empty());
    assert!(after.is_empty(), "{after:?}");
    assert_eq!(f.current_term(), 2, "in memory, never stored nor answered");
    let (reply, _) = ask(&mut f, REQUEST_PRE_VOTE, &pre_vote(&m1, 2));
    assert!(
        reply
            .unwrap_err()
            .message
            .starts_with("this node stopped coordinating")
    );
}

#[test]
fn a_follower_that_halts_follows_no_manager() {
    let mut f = follower();
    effects(&mut f);
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    )
    .0
    .unwrap();
    f.applier_mut().fail_store = Some("full".into());
    let (reply, rest) = ask(&mut f, COMMIT_STATE, &commit(1, 1));
    assert_eq!(reply.unwrap_err().message, "full");
    assert_eq!(f.halted(), Some("full"));
    assert_eq!(f.leader(), None);
    assert_eq!(
        rest,
        [
            Effect::Mode {
                mode: oss_stock_coordination::Mode::Candidate,
                leader: None,
            },
            Effect::Halted {
                reason: "full".into(),
            },
        ]
    );
}

#[test]
fn a_nodes_text_has_every_part() {
    use oss_transport::node::TransportAddress;
    use std::net::{IpAddr, Ipv6Addr};

    let mut n = node("n", 1, false);
    n.name = "name".into();
    n.address = TransportAddress {
        ip: IpAddr::V6(Ipv6Addr::LOCALHOST),
        host: "::1".into(),
        port: 9300,
    };
    n.stream_address = Some(n.address.clone());
    n.roles
        .push(oss_transport::node::NodeRole::new("master", "m", false));
    n.attributes = vec![
        ("a".into(), "1".into()),
        ("remote_store.state.repository".into(), "r".into()),
        ("b".into(), "2".into()),
        ("remote_publication.x".into(), "y".into()),
    ];
    assert_eq!(
        node_text(&n),
        "{name}{n-id}{n-eph}{n}{[::1]:9300}{[::1]:9300}{dm}{a=1, b=2}"
    );
    n.name.clear();
    n.roles.clear();
    n.attributes.clear();
    n.stream_address = None;
    assert_eq!(node_text(&n), "{n-id}{n-eph}{n}{[::1]:9300}");
}
