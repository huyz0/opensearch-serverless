//! Where a full group would cut (docs/specs/ebs-state-role AC-36): at half
//! the bytes, on a directory boundary, never leaving the lower half empty.

// ARITH: test indices are small and bounded.
#![allow(clippy::arithmetic_side_effects)]

use oss_state::command::Query;
use oss_state::wire::{Request, decode_reply, decode_request, encode_reply, encode_request};
use oss_state::{Kv, Op, Reply};

fn kv_of(keys: &[(&str, usize)]) -> Kv {
    let mut kv = Kv::new(1 << 20);
    for (i, (k, n)) in keys.iter().enumerate() {
        let put = Op::Create {
            key: (*k).to_owned(),
            value: vec![1; *n],
            rand: i as u64 + 1,
        };
        assert!(matches!(kv.apply_at(&put, i as u64 + 1), Reply::Swap(_)));
    }
    kv
}

#[test]
fn the_cut_falls_at_half_the_bytes_on_a_directory_boundary() {
    // Four tenants of two keys each, equal bytes: half is inside the
    // second tenant, so the cut moves on to the third tenant's first key.
    let kv = kv_of(&[
        ("t/a/1", 100),
        ("t/a/2", 100),
        ("t/b/1", 100),
        ("t/b/2", 100),
        ("t/c/1", 100),
        ("t/c/2", 100),
        ("t/d/1", 100),
        ("t/d/2", 100),
    ]);
    assert_eq!(kv.split_point().as_deref(), Some("t/c/1"));
}

#[test]
fn one_large_register_does_not_leave_the_lower_half_empty() {
    let kv = kv_of(&[("a/1", 10_000), ("b/1", 10), ("b/2", 10)]);
    // Half of the bytes is inside the first key, so the cut is at the first
    // key after it whose directory differs.
    assert_eq!(kv.split_point().as_deref(), Some("b/1"));
    // A single key, or none, cannot be cut.
    assert_eq!(kv_of(&[("a/1", 10)]).split_point(), None);
    assert_eq!(kv_of(&[]).split_point(), None);
}

#[test]
fn keys_of_one_directory_cut_at_the_key_that_crosses_half() {
    let kv = kv_of(&[("d/1", 50), ("d/2", 50), ("d/3", 50), ("d/4", 50)]);
    assert_eq!(kv.split_point().as_deref(), Some("d/3"));
}

#[test]
fn the_question_and_its_answer_cross_the_wire() {
    let ask = Request::Query(Query::SplitPoint);
    let mut buf = Vec::new();
    encode_request(&ask, &mut buf);
    assert_eq!(decode_request(&buf), Some(ask));
    let reply = Kv::new(1 << 20).query(&Query::SplitPoint);
    assert_eq!(
        reply,
        Reply::SplitPoint {
            used: 0,
            max: 1 << 20,
            at: None
        }
    );
    for r in [
        reply,
        Reply::SplitPoint {
            used: 5,
            max: 9,
            at: Some("k/1".into()),
        },
    ] {
        let mut b = Vec::new();
        encode_reply(&r, &mut b);
        assert_eq!(decode_reply(&b), Some(r));
    }
}

#[test]
fn a_huge_last_register_is_cut_off_alone() {
    let kv = kv_of(&[("a", 1), ("b", 1), ("c", 1_000)]);
    assert_eq!(kv.split_point().as_deref(), Some("c"));
}

/// docs/specs/metadata-on-state/SPEC.md AC-42: the cut for a split by write
/// rate is where the writes, not the bytes, fall in two; a refused write
/// counts too, as load.
#[test]
fn the_write_point_cuts_where_the_writes_fall_in_two() {
    // Most bytes low, every write high.
    let mut kv = kv_of(&[("a/1", 5_000), ("a/2", 5_000), ("z/1", 1)]);
    assert_eq!(
        kv.query(&Query::WritePoint),
        Reply::SplitPoint {
            used: kv.bytes() as u64,
            max: 1 << 20,
            at: None
        },
        "three writes are too few to cut"
    );
    for i in 0..40u64 {
        kv.apply(&Op::Create {
            key: format!("z/{:02}", i % 20),
            value: vec![1],
            rand: 100 + i,
        });
    }
    let Reply::SplitPoint { at, .. } = kv.query(&Query::WritePoint) else {
        panic!("a split point");
    };
    // 43 writes: a/1, a/2, z/1 and each of z/00..z/19 twice; the 22nd.
    assert_eq!(at.as_deref(), Some("z/09"));
    assert_eq!(
        kv.split_point().as_deref(),
        Some("z/00"),
        "the bytes cut below every hot key"
    );
    let ask = Request::Query(Query::WritePoint);
    let mut buf = Vec::new();
    encode_request(&ask, &mut buf);
    assert_eq!(decode_request(&buf), Some(ask));
}
