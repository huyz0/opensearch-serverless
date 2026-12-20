//! A split and a member change never overlap: the leader refuses the second
//! while the first is uncommitted or pending.

use super::figure8_tests::{ack, elected};
use super::tests::sync_all;
use super::*;
use crate::members::MemberOp;
use crate::range::RangeOp;

fn split() -> Op {
    Op::Range(RangeOp::Split {
        at: "m".into(),
        child: 1 << 32 | 9,
        replicas: vec![0, 1, 2, 3, 4],
    })
}

fn add() -> Op {
    Op::Member(MemberOp::AddLearner {
        id: 9,
        node: "n9".into(),
    })
}

fn refused(r: &mut Raft, req: u64, op: Op) -> Option<&'static str> {
    sync_all(r, Input::Propose { req, op })
        .into_iter()
        .find_map(|a| match a {
            Action::Respond {
                req: q,
                reply: Reply::Refused(why),
            } if q == req => Some(why),
            _ => None,
        })
}

fn leader(bug: Bug) -> Raft {
    let (mut r, term) = elected(bug);
    ack(&mut r, 1, term, 3);
    ack(&mut r, 2, term, 3);
    assert_eq!(r.commit_index(), 3);
    r
}

#[test]
fn a_member_change_is_refused_while_a_split_is_uncommitted() {
    let mut r = leader(Bug::None);
    assert_eq!(refused(&mut r, 1, split()), None);
    assert_eq!(refused(&mut r, 2, add()), Some("a split is pending"));
}

#[test]
fn a_split_is_refused_while_a_member_change_is_uncommitted() {
    let mut r = leader(Bug::None);
    assert_eq!(refused(&mut r, 1, add()), None);
    assert_eq!(
        refused(&mut r, 2, split()),
        Some("membership change in flight")
    );
}

#[test]
fn the_planted_faults_let_the_second_change_through() {
    let mut r = leader(Bug::MemberDuringSplit);
    assert_eq!(refused(&mut r, 1, split()), None);
    assert_eq!(refused(&mut r, 2, add()), None);
    let mut r = leader(Bug::SplitDuringMember);
    assert_eq!(refused(&mut r, 1, add()), None);
    assert_eq!(refused(&mut r, 2, split()), None);
}

#[test]
fn a_replica_with_no_configuration_grants_no_vote() {
    let mut r = Raft::new(2, vec![], Config::default(), HardState::default(), vec![]);
    for msg in [
        Msg::PreVote {
            term: 5,
            last_index: 9,
            last_term: 4,
        },
        Msg::Vote {
            term: 5,
            last_index: 9,
            last_term: 4,
        },
    ] {
        let acts = sync_all(&mut r, Input::Recv { from: 0, msg });
        let granted = acts.iter().any(|a| {
            matches!(
                a,
                Action::Send {
                    msg: Msg::PreVoteReply { granted: true, .. }
                        | Msg::VoteReply { granted: true, .. },
                    ..
                }
            )
        });
        assert!(!granted);
    }
}

#[test]
fn a_split_is_refused_unless_its_replicas_are_the_current_voters() {
    let mut r = leader(Bug::None);
    let stale = Op::Range(RangeOp::Split {
        at: "m".into(),
        child: 1 << 32 | 9,
        replicas: vec![0, 1, 2],
    });
    assert_eq!(
        refused(&mut r, 1, stale),
        Some("the replicas are not the group's voters")
    );
}

fn open_flag(r: &Raft) -> u8 {
    match r.answer(&crate::command::Query::Members) {
        Reply::Members(bytes) => bytes[0],
        other => panic!("{other:?}"),
    }
}

#[test]
fn the_members_answer_says_whether_a_change_is_still_uncommitted() {
    let mut r = leader(Bug::None);
    assert_eq!(open_flag(&r), 0);
    assert_eq!(refused(&mut r, 1, add()), None);
    assert_eq!(open_flag(&r), 1);
    let term = r.term();
    ack(&mut r, 1, term, 4);
    ack(&mut r, 2, term, 4);
    assert_eq!(r.commit_index(), 4);
    assert_eq!(open_flag(&r), 0);
}
