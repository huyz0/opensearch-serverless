//! What the follower promises its host: a committed state is kept until
//! applied, calls to a node fail when its connection drops, discovery
//! releases the connections it no longer needs, the first publication of
//! a term runs the join validators, and a state past the host's limit is
//! refused.

use oss_stock_coordination::actions::{
    COMMIT_STATE, JOIN, PUBLISH_STATE, START_JOIN, VALIDATE_JOIN,
};
use oss_stock_coordination::wire::{ApplyCommitRequest, StartJoinRequest, encode};
use oss_stock_coordination::{Effect, Mode, RequestId};
use oss_transport::stream::TaskId;

use crate::follower::{ask, effects, follower, node, publish_body, sends, state};

fn commit_body(term: i64, version: i64) -> Vec<u8> {
    encode(1 << 20, |o| {
        ApplyCommitRequest {
            parent: TaskId::EMPTY,
            source: node("m1", 1, true),
            term,
            version,
        }
        .write(o)
    })
    .unwrap()
}

#[test]
fn a_commit_keeps_its_state_while_a_later_publication_is_accepted() {
    let mut f = follower();
    effects(&mut f);
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    )
    .0
    .unwrap();
    f.request(11, RequestId(2), COMMIT_STATE, &commit_body(1, 1));
    let apply = effects(&mut f)
        .into_iter()
        .find_map(|e| match e {
            Effect::Apply {
                request,
                term,
                version,
                ..
            } => Some((request, term, version)),
            _ => None,
        })
        .expect("an apply");
    assert_eq!(apply, (RequestId(2), 1, 1));
    // The manager moves on before this node has applied version 1.
    ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 2, "c")),
    )
    .0
    .unwrap();
    assert_eq!(f.accepted().version, 2);
    // The host applies what was committed, not what was accepted since.
    f.applier_mut().apply_committed(1, 1);
    f.applied(12, RequestId(2), Ok(()));
    assert!(effects(&mut f).contains(&Effect::Reply {
        request: RequestId(2),
        result: Ok(Vec::new()),
    }));
    assert_eq!(f.applier().applied[0].version, 1);
}

#[test]
fn a_dropped_connection_fails_the_calls_to_that_node() {
    let mut f = follower();
    effects(&mut f);
    let m2 = node("m2", 2, true);
    let start = StartJoinRequest {
        parent: TaskId::EMPTY,
        source: m2.clone(),
        term: 5,
    };
    let (reply, rest) = ask(
        &mut f,
        START_JOIN,
        &encode(1 << 20, |o| start.write(o)).unwrap(),
    );
    reply.unwrap();
    assert_eq!(sends(&rest, JOIN).len(), 1);
    assert!(f.join_pending());
    // A join has no deadline: only the dropped connection settles it.
    f.tick(600_000);
    assert!(f.join_pending());
    f.disconnected(600_001, &node("m1", 1, true));
    assert!(f.join_pending(), "another node's connection");
    f.disconnected(600_002, &m2);
    assert!(!f.join_pending());
}

#[test]
fn following_a_manager_releases_the_probed_connections() {
    let mut f = follower();
    let m1 = node("m1", 1, true);
    effects(&mut f);
    f.connected(1, &m1.address, m1.clone());
    effects(&mut f);
    let (reply, rest) = ask(
        &mut f,
        PUBLISH_STATE,
        &publish_body(&state(Some("m1"), 1, 1, "c")),
    );
    reply.unwrap();
    assert_eq!(f.mode(), Some(Mode::Follower));
    assert!(rest.contains(&Effect::Release {
        address: m1.address.clone()
    }));
}

#[test]
fn the_first_publication_of_a_term_runs_the_join_validators() {
    let mut f = follower();
    effects(&mut f);
    let publish = |f: &mut _, term, version| {
        ask(
            f,
            PUBLISH_STATE,
            &publish_body(&state(Some("m1"), term, version, "c")),
        )
        .0
    };
    publish(&mut f, 1, 1).unwrap();
    assert_eq!(f.applier().pending_validations, 1);
    publish(&mut f, 1, 2).unwrap();
    assert_eq!(f.applier().pending_validations, 1, "the same term");
    f.applier_mut().refuse_validation = Some("index [i] is too new".into());
    let refused = publish(&mut f, 2, 3).unwrap_err();
    assert_eq!(refused.message, "index [i] is too new");
    assert_eq!((f.accepted().term, f.accepted().version), (1, 2));
    assert_eq!(
        f.current_term(),
        1,
        "the term moves only after the validators"
    );
}

#[test]
fn a_state_past_the_hosts_limit_is_refused() {
    let mut f = follower();
    effects(&mut f);
    f.set_state_limit(16);
    let big = state(Some("m1"), 1, 1, "c");
    let refused = ask(&mut f, PUBLISH_STATE, &publish_body(&big))
        .0
        .unwrap_err();
    assert!(refused.message.starts_with("failed to read the request"));
    let plain = encode(1 << 20, |o| {
        TaskId::EMPTY.write(o)?;
        o.bytes(&big.bytes())
    })
    .unwrap();
    let refused = ask(&mut f, VALIDATE_JOIN, &plain).0.unwrap_err();
    assert!(refused.message.starts_with("failed to read the request"));
    // A state of exactly the limit is read.
    f.set_state_limit(big.bytes().len());
    ask(&mut f, VALIDATE_JOIN, &plain).0.unwrap();
    assert_eq!(f.accepted().version, 0);
}
