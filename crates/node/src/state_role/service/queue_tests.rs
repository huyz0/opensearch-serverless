//! The byte bounds of a driver's queues (`#[cfg(test)]`, docs/specs/ebs-state-role AC-42).

use super::*;
use oss_state::{Entry, Op};

#[test]
fn a_queue_takes_what_fits_and_a_big_one_alone() {
    assert!(admits(3, 10, 5, 15));
    assert!(!admits(3, 10, 6, 15));
    // Empty: whatever its size, or it could never be taken.
    assert!(admits(0, 0, 1 << 30, 15));
    // Not empty with a huge item held: the next waits.
    assert!(!admits(1, 1 << 30, 1, 15));
    assert!(!admits(1, usize::MAX, usize::MAX, usize::MAX - 1));
}

#[test]
fn a_message_weighs_its_entries_and_its_snapshot_piece() {
    let small = Msg::PreVoteReply {
        term: 1,
        granted: true,
    };
    let entry = |n: usize| Entry {
        term: 1,
        index: 1,
        op: Op::Create {
            key: "k".into(),
            value: vec![0; n],
            rand: 0,
        },
    };
    let append = |n: usize| Msg::Append {
        term: 1,
        prev_index: 0,
        prev_term: 0,
        entries: vec![entry(n)],
        commit: 0,
        ctx: 0,
    };
    assert!(append(1 << 20).bytes() > 1 << 20);
    assert!(append(1 << 20).bytes() > append(10).bytes());
    assert!(small.bytes() < 200);
    let chunk = Msg::SnapChunk {
        term: 1,
        index: 1,
        snap_term: 1,
        offset: 0,
        data: vec![0; 4096],
        done: false,
    };
    assert!(chunk.bytes() >= 4096);
}
