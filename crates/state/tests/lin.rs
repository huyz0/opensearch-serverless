//! The checker itself: it must reject what no order explains.

use oss_blob::register::SwapOutcome;
use oss_state::sim::lin::{Call, HistOp, Res, check_all, linearizable};
use std::collections::BTreeMap;

fn op(invoke: u64, ret: Option<u64>, call: Call, res: Option<Res>) -> HistOp {
    HistOp {
        invoke,
        ret,
        call,
        res,
    }
}

fn create(v: &[u8], rand: u64) -> Call {
    Call::Create {
        value: v.to_vec(),
        rand,
    }
}

fn gen_of(rand: u64) -> u64 {
    oss_blob::register::bump_generation(0, rand).unwrap()
}

#[test]
fn a_read_after_an_acked_write_must_see_it() {
    let g = gen_of(1);
    let write = op(
        0,
        Some(2),
        create(b"1", 1),
        Some(Res::Swap(SwapOutcome::Applied(g))),
    );
    let stale = op(3, Some(4), Call::Get, Some(Res::Value(None)));
    assert!(!linearizable(&[write.clone(), stale]));
    let fresh = op(
        3,
        Some(4),
        Call::Get,
        Some(Res::Value(Some((g, b"1".to_vec())))),
    );
    assert!(linearizable(&[write.clone(), fresh]));
    // Overlapping, either order is allowed.
    let overlapping = op(1, Some(4), Call::Get, Some(Res::Value(None)));
    assert!(linearizable(&[write, overlapping]));
}

#[test]
fn an_unknown_write_may_have_applied_or_not() {
    let g = gen_of(1);
    let maybe = op(0, None, create(b"1", 1), None);
    let saw = op(
        5,
        Some(6),
        Call::Get,
        Some(Res::Value(Some((g, b"1".to_vec())))),
    );
    let missed = op(5, Some(6), Call::Get, Some(Res::Value(None)));
    assert!(linearizable(&[maybe.clone(), saw]));
    assert!(linearizable(&[maybe, missed]));
}

#[test]
fn swaps_deletes_and_conflicts_follow_the_register_contract() {
    let g = gen_of(1);
    let h = vec![
        op(
            0,
            Some(1),
            create(b"1", 1),
            Some(Res::Swap(SwapOutcome::Applied(g))),
        ),
        op(
            2,
            Some(3),
            create(b"2", 2),
            Some(Res::Swap(SwapOutcome::Conflict(Some(g)))),
        ),
        op(
            4,
            Some(5),
            Call::Swap {
                expected: g,
                value: b"3".to_vec(),
                rand: 3,
            },
            Some(Res::Swap(SwapOutcome::Applied(g + 1))),
        ),
        op(
            6,
            Some(7),
            Call::Swap {
                expected: g,
                value: b"4".to_vec(),
                rand: 4,
            },
            Some(Res::Swap(SwapOutcome::Conflict(Some(g + 1)))),
        ),
        op(
            8,
            Some(9),
            Call::Delete { expected: g },
            Some(Res::Deleted(false)),
        ),
        op(
            10,
            Some(11),
            Call::Delete { expected: g + 1 },
            Some(Res::Deleted(true)),
        ),
        op(
            12,
            Some(13),
            Call::Swap {
                expected: 0,
                value: b"5".to_vec(),
                rand: 9,
            },
            Some(Res::Swap(SwapOutcome::Applied(gen_of(9)))),
        ),
        op(
            14,
            Some(15),
            Call::Get,
            Some(Res::Value(Some((gen_of(9), b"5".to_vec())))),
        ),
    ];
    assert!(linearizable(&h));
    // A generation out of range refuses the swap, as the registers do.
    let top = i64::MAX as u64;
    let out = op(
        0,
        Some(1),
        Call::Swap {
            expected: top,
            value: Vec::new(),
            rand: 1,
        },
        Some(Res::Swap(SwapOutcome::Conflict(Some(0)))),
    );
    assert!(linearizable(&[out]));
}

#[test]
fn a_history_no_order_explains_names_its_key() {
    let g = gen_of(1);
    let bad = vec![
        op(
            0,
            Some(1),
            create(b"1", 1),
            Some(Res::Swap(SwapOutcome::Applied(g))),
        ),
        op(2, Some(3), Call::Get, Some(Res::Value(None))),
    ];
    let good = vec![op(0, Some(1), Call::Get, Some(Res::Value(None)))];
    let mut all = BTreeMap::new();
    all.insert("a".to_owned(), good);
    check_all(&all).unwrap();
    all.insert("b".to_owned(), bad);
    assert_eq!(check_all(&all).unwrap_err().key, "b");
}

#[test]
fn a_call_sent_at_the_tick_of_an_answer_follows_it() {
    let g = gen_of(1);
    let write = op(
        0,
        Some(2),
        create(b"1", 1),
        Some(Res::Swap(SwapOutcome::Applied(g))),
    );
    let stale = op(2, Some(4), Call::Get, Some(Res::Value(None)));
    assert!(!linearizable(&[write, stale]));
}
