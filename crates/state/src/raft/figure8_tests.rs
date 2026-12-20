//! The paper's figure 8, fed by hand: a leader never commits an entry of an
//! earlier term by counting its copies, because a later leader that lacks
//! the entry could still win and overwrite it.

use super::tests::sync_all;
use super::*;

fn entry(term: u64, index: u64, op: Op) -> Entry {
    Entry { term, index, op }
}

// Replica 0 of five holds the old leader's unreplicated-enough entry at
// index 2 (term 2), campaigns, and is elected with the votes of 1 and 2.
pub(super) fn elected(bug: Bug) -> (Raft, u64) {
    let create = Op::Create {
        key: "x".into(),
        value: b"1".to_vec(),
        rand: 7,
    };
    let log = vec![entry(1, 1, Op::Noop), entry(2, 2, create)];
    let cfg = Config {
        bug,
        ..Config::default()
    };
    let mut r = Raft::new(
        0,
        vec![0, 1, 2, 3, 4],
        cfg,
        HardState {
            term: 2,
            vote: None,
        },
        log,
    );
    let mut term = 0;
    for _ in 0..400 {
        for a in sync_all(&mut r, Input::Tick) {
            if let Action::Send {
                msg: Msg::PreVote { term: t, .. },
                ..
            } = a
            {
                term = t;
            }
        }
        if term != 0 {
            break;
        }
    }
    assert_ne!(term, 0, "the replica never campaigned");
    for from in [1, 2] {
        sync_all(
            &mut r,
            Input::Recv {
                from,
                msg: Msg::PreVoteReply {
                    term,
                    granted: true,
                },
            },
        );
    }
    for from in [1, 2] {
        sync_all(
            &mut r,
            Input::Recv {
                from,
                msg: Msg::VoteReply {
                    term,
                    granted: true,
                },
            },
        );
    }
    assert_eq!(r.role(), Role::Leader);
    (r, term)
}

pub(super) fn ack(r: &mut Raft, from: NodeId, term: u64, index: u64) {
    sync_all(
        r,
        Input::Recv {
            from,
            msg: Msg::AppendReply {
                term,
                success: true,
                index,
                ctx: 0,
            },
        },
    );
}

#[test]
fn a_leader_commits_an_old_entry_only_with_one_of_its_own_term() {
    let (mut r, term) = elected(Bug::None);
    // Three of five hold index 2, an entry of term 2: not committed.
    ack(&mut r, 1, term, 2);
    ack(&mut r, 2, term, 2);
    assert!(r.commit_index() < 2, "committed {}", r.commit_index());
    // Once a quorum holds the leader's own entry at index 3, both commit.
    ack(&mut r, 1, term, 3);
    ack(&mut r, 2, term, 3);
    assert_eq!(r.commit_index(), 3);
}

#[test]
fn a_leader_that_counts_old_copies_commits_early_and_the_test_sees_it() {
    let (mut r, term) = elected(Bug::CommitOldTerm);
    ack(&mut r, 1, term, 2);
    ack(&mut r, 2, term, 2);
    assert_eq!(r.commit_index(), 2, "the planted fault is not reached");
}
