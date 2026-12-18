//! A group restored from a backup starts at a term above anything the lost
//! cluster reached: a surviving old voter, with its longer log of lower
//! terms, never wins a vote against the restored replicas.

use crate::kv::Kv;
use crate::members::Members;
use crate::raft::tests::sync_all;
use crate::raft::{Action, Bug, Config, HardState, Input, Msg, Raft, Role};

const SHIFT: u64 = 1 << 32;

// A replica seeded from a backup at index and term `SHIFT + 10`, then
// elected with replica 1's votes.
fn restored_leader(bug: Bug) -> Raft {
    let cfg = Config {
        bug,
        ..Config::default()
    };
    let at = SHIFT + 10;
    let mut r = Raft::new(0, vec![0, 1, 2], cfg, HardState::default(), Vec::new()).restore(
        at,
        at,
        0,
        Kv::new(1 << 20),
        Members::bootstrap(&[0, 1, 2]),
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
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::PreVoteReply {
                term,
                granted: true,
            },
        },
    );
    sync_all(
        &mut r,
        Input::Recv {
            from: 1,
            msg: Msg::VoteReply {
                term,
                granted: true,
            },
        },
    );
    assert_eq!(r.role(), Role::Leader);
    r
}

// Replica 2 of the lost cluster comes back with its volume: term 7, a log
// of 20 entries whose last is of term 5. The restored replica has stepped
// down (another restored replica answered at a higher term, where one was
// reached), then the old voter campaigns at term 7.
fn old_voter_wins(r: &mut Raft) -> bool {
    if r.term() < 6 {
        sync_all(
            r,
            Input::Recv {
                from: 1,
                msg: Msg::VoteReply {
                    term: 6,
                    granted: false,
                },
            },
        );
    }
    let actions = sync_all(
        r,
        Input::Recv {
            from: 2,
            msg: Msg::Vote {
                term: 7,
                last_index: 20,
                last_term: 5,
            },
        },
    );
    actions.iter().any(|a| {
        matches!(
            a,
            Action::Send {
                to: 2,
                msg: Msg::VoteReply { granted: true, .. }
            }
        )
    })
}

#[test]
fn a_restored_leader_is_at_the_snapshots_term_and_an_old_voter_never_wins_its_vote() {
    let mut r = restored_leader(Bug::None);
    assert!(r.term() > SHIFT + 10, "term {}", r.term());
    // The first leader's entry is of its own term, above the snapshot's.
    assert!(r.last_term() > SHIFT + 10, "last term {}", r.last_term());
    assert!(!old_voter_wins(&mut r));
}

#[test]
fn a_restored_replica_left_below_the_snapshots_term_gives_its_vote_to_an_old_voter() {
    let mut r = restored_leader(Bug::TermBelowSnapshot);
    assert!(r.last_term() < SHIFT, "log terms went down");
    assert!(old_voter_wins(&mut r));
}
