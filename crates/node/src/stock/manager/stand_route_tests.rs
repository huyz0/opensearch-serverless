//! Requests routed while the caretaker holds the term.

use oss_stock_coordination::actions::{
    COMMIT_STATE, FOLLOWER_CHECK, JOIN, LEADER_CHECK, PUBLISH_STATE, REQUEST_PRE_VOTE, START_JOIN,
};
use oss_stock_coordination::wire::{
    JoinRequest, MAX_MESSAGE_BYTES, PreVoteResponse, RejectionKind, encode,
};
use oss_transport::stream::TaskId;

use super::super::{CALLS, owns};
use super::{Out, Rig, TERM, VERSION, java};

fn term_moving(action: &str, term: i64) -> Vec<u8> {
    use oss_stock_coordination::wire::{
        ApplyCommitRequest, FollowerCheckRequest, StartJoinRequest,
    };
    let j1 = java("j1", 19301);
    encode(MAX_MESSAGE_BYTES, |o| match action {
        START_JOIN => StartJoinRequest {
            parent: TaskId::EMPTY,
            source: j1.clone(),
            term,
        }
        .write(o),
        COMMIT_STATE => ApplyCommitRequest {
            parent: TaskId::EMPTY,
            source: j1.clone(),
            term,
            version: VERSION,
        }
        .write(o),
        _ => FollowerCheckRequest {
            parent: TaskId::EMPTY,
            term,
            sender: j1.clone(),
        }
        .write(o),
    })
    .unwrap()
}

#[test]
fn requests_that_move_the_term_go_back_to_the_follower() {
    for (action, term) in [
        (START_JOIN, TERM + 1),
        (COMMIT_STATE, TERM),
        (FOLLOWER_CHECK, TERM),
        (PUBLISH_STATE, 0),
    ] {
        let mut rig = Rig::new("stand-route");
        rig.fire();
        assert!(rig.stand.holds());
        assert!(
            !rig.ask(1, LEADER_CHECK, &[]),
            "a candidate leaves leader checks to the follower"
        );
        assert!(rig.stand.holds());
        let body = if action == PUBLISH_STATE {
            Vec::new()
        } else {
            term_moving(action, term)
        };
        assert!(!rig.ask(2, action, &body), "{action}");
        assert!(!rig.stand.holds(), "{action} from a manager ends standing");
        assert!(rig.follower.applier().votes());
        assert!(
            !rig.ask(3, REQUEST_PRE_VOTE, &[]),
            "the follower answers now"
        );
    }
}

#[test]
fn an_older_term_moving_request_is_refused_and_the_stand_goes_on() {
    let mut rig = Rig::new("stand-stale");
    rig.fire();
    rig.outs();
    let cases = [
        (
            START_JOIN,
            TERM,
            "incoming term 3 not greater than current term 3",
        ),
        (
            COMMIT_STATE,
            TERM - 1,
            "incoming term 2 does not match current term 3",
        ),
        (
            FOLLOWER_CHECK,
            TERM - 1,
            "onFollowerCheckRequest: current term is 3 but follower check request has term 2",
        ),
    ];
    for (n, (action, term, words)) in cases.into_iter().enumerate() {
        assert!(rig.ask(n as u64, action, &term_moving(action, term)));
        let outs = rig.outs();
        assert!(
            matches!(
                outs.first(),
                Some(Out::Reply { result: Err(r), .. })
                    if r.kind == RejectionKind::CoordinationState && r.message == words
            ),
            "{action}: {outs:?}"
        );
        assert!(rig.stand.holds());
    }
    assert!(
        !rig.ask(9, START_JOIN, b"\x01"),
        "unreadable: the follower's"
    );
}

#[test]
fn the_lent_voter_stores_nothing_and_calls_are_told_apart() {
    use oss_stock_coordination::Applier;
    let mut rig = Rig::new("stand-lent");
    rig.fire();
    let refused = rig.follower.applier_mut().store_term(TERM + 9).unwrap_err();
    assert_eq!(refused.kind, RejectionKind::IllegalState);
    assert!(rig.follower.applier_mut().store_pending().is_err());
    assert!(
        rig.follower
            .applier_mut()
            .store_commit(TERM, VERSION)
            .is_err()
    );
    assert!(owns(oss_stock_coordination::CallId(CALLS | 1)));
    assert!(!owns(oss_stock_coordination::CallId(1)));
}

#[test]
fn a_join_without_a_vote_or_unreadable_is_refused() {
    let mut rig = Rig::new("stand-join");
    rig.fire();
    rig.outs();
    let request = JoinRequest {
        parent: TaskId::EMPTY,
        source: rig.j1.clone(),
        minimum_term: TERM,
        join: None,
    };
    let body = encode(MAX_MESSAGE_BYTES, |o| request.write(o)).unwrap();
    assert!(rig.ask(1, JOIN, &body));
    assert!(rig.ask(2, JOIN, b"\x01"));
    assert!(rig.ask(3, REQUEST_PRE_VOTE, b"\x01"));
    let outs = rig.outs();
    let refusals: Vec<_> = outs
        .iter()
        .filter_map(|out| match out {
            Out::Reply {
                result: Err(rejection),
                ..
            } => Some((rejection.kind, rejection.message.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(refusals.len(), 3);
    assert_eq!(
        refusals[0].1,
        "this node stands for election and takes no joiner without a vote"
    );
    assert!(refusals[1].1.starts_with("failed to read the request: "));
    assert_eq!(refusals[2].0, RejectionKind::IllegalState);
    assert!(rig.stand.holds());
}

#[test]
fn a_pre_vote_while_standing_is_answered_by_the_caretaker() {
    let mut rig = Rig::new("stand-prevote");
    rig.fire();
    rig.outs();
    let asked = oss_stock_coordination::wire::PreVoteRequest {
        parent: TaskId::EMPTY,
        source: rig.j1.clone(),
        current_term: TERM,
    };
    let body = encode(MAX_MESSAGE_BYTES, |o| asked.write(o)).unwrap();
    assert!(rig.ask(1, REQUEST_PRE_VOTE, &body));
    let outs = rig.outs();
    let Some(Out::Reply {
        result: Ok(bytes), ..
    }) = outs.first()
    else {
        panic!("an answer: {outs:?}");
    };
    let answer =
        oss_stock_coordination::wire::decode(bytes, "a pre-vote answer", PreVoteResponse::read)
            .unwrap();
    assert_eq!(answer.current_term, TERM);
    assert_eq!(answer.last_accepted_version, VERSION);
}
