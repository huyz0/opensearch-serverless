//! Entries in flight, fed by hand: a leader sends each entry to a follower
//! once, however many answers to older appends arrive before the
//! follower's answer to it, and sends it again only when the follower
//! refuses a gap.

use super::quiesce_tests::{ack, leader, leader_with, sends};
use super::tests::sync_all;
use super::*;

// The entries each append to `peer` carries, by first index.
fn appends_to(actions: &[Action], peer: NodeId) -> Vec<(u64, usize)> {
    sends(actions)
        .into_iter()
        .filter_map(|(to, m)| match m {
            Msg::Append {
                prev_index,
                entries,
                ..
            } if to == peer => Some((prev_index, entries.len())),
            _ => None,
        })
        .collect()
}

fn propose(r: &mut Raft, req: u64) -> Vec<Action> {
    sync_all(r, Input::Propose { req, op: Op::Noop })
}

#[test]
fn an_answer_to_an_older_append_does_not_send_the_entry_in_flight_again() {
    // Commit 1, held by 1; entry 2 goes out to both peers.
    let mut r = leader(Bug::None);
    let out = propose(&mut r, 1);
    assert_eq!(appends_to(&out, 1), vec![(1, 1)], "entry 2 sent once");
    // Answers to older appends (heartbeats) arrive while entry 2 is on its
    // way: none sends it again.
    for ctx in 1..=20 {
        let out = sync_all(&mut r, ack(1, 1, true, ctx));
        let carrying: Vec<_> = appends_to(&out, 1)
            .into_iter()
            .filter(|(_, n)| *n > 0)
            .collect();
        assert!(carrying.is_empty(), "answer {ctx} resent {carrying:?}");
    }
    // Its own answer commits it.
    sync_all(&mut r, ack(1, 2, true, 21));
    assert_eq!(r.commit_index(), 2);
}

#[test]
fn a_lost_entry_is_sent_again_once_the_follower_refuses_the_gap() {
    let mut r = leader(Bug::None);
    // Entry 2 is lost on its way to 1; entry 3 goes after it alone.
    propose(&mut r, 1);
    let out = propose(&mut r, 2);
    assert_eq!(appends_to(&out, 1), vec![(2, 1)]);
    // 1 refuses the gap, naming what it holds: both entries come again.
    let out = sync_all(&mut r, ack(1, 1, false, 0));
    assert_eq!(appends_to(&out, 1), vec![(1, 2)]);
    sync_all(&mut r, ack(1, 3, true, 0));
    assert_eq!(r.commit_index(), 3);
}

#[test]
fn a_heartbeat_finds_a_lost_entry_when_no_write_follows_it() {
    let mut r = leader(Bug::None);
    propose(&mut r, 1);
    // Nothing more is written: the next heartbeat names entry 2 as held,
    // 1 refuses it, and entry 2 is sent again.
    let mut beat = None;
    for _ in 0..40 {
        let out = sync_all(&mut r, Input::Tick);
        if let Some(found) = appends_to(&out, 1).first().copied() {
            beat = Some(found);
            break;
        }
    }
    assert_eq!(beat, Some((2, 0)), "a heartbeat past entry 2");
    let out = sync_all(&mut r, ack(1, 1, false, 0));
    assert_eq!(appends_to(&out, 1), vec![(1, 1)]);
    sync_all(&mut r, ack(1, 2, true, 0));
    assert_eq!(r.commit_index(), 2);
}

#[test]
fn a_removed_replica_s_farewell_starts_after_what_it_holds() {
    let mut r = leader(Bug::None);
    // 2 is removed (entry 2), and entry 3 goes out after its removal, to
    // it too while it is still being told.
    let out = sync_all(
        &mut r,
        Input::Propose {
            req: 1,
            op: Op::Member(crate::members::MemberOp::Remove { id: 2 }),
        },
    );
    assert!(appends_to(&out, 2).contains(&(1, 1)), "the removal to 2");
    let out = propose(&mut r, 2);
    assert_eq!(appends_to(&out, 2), vec![(2, 1)], "entry 3 in flight to 2");
    sync_all(&mut r, ack(1, 3, true, 0));
    assert_eq!(r.commit_index(), 3);
    // 2 answers for its removal: the last append it is sent starts right
    // after entry 2, so it fits whether or not entry 3 arrived.
    let out = sync_all(&mut r, ack(2, 2, true, 0));
    assert_eq!(appends_to(&out, 2), vec![(2, 1)]);
}

#[test]
fn a_batch_cut_short_leaves_the_rest_to_send_after_it() {
    let mut r = leader_with(Config {
        quiesce_ticks: 4,
        max_batch_entries: 2,
        ..Config::default()
    });
    for req in 1..=4 {
        propose(&mut r, req);
    }
    // 1 lost entries 2 to 5: it refuses, and gets the first batch of two.
    let out = sync_all(&mut r, ack(1, 1, false, 0));
    assert_eq!(appends_to(&out, 1), vec![(1, 2)]);
    // Its answer to that batch sends the two after it, not nothing.
    let out = sync_all(&mut r, ack(1, 3, true, 0));
    assert_eq!(appends_to(&out, 1), vec![(3, 2)]);
}
