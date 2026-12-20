//! docs/specs/ebs-settings AC-13: health is yellow while writers' leases
//! say shards are held back short of copies.

use oss_coordinator::cluster::health::{
    HeadRead, IndexInput, Params, Short, Status, compute, compute_with_short, refuse,
};

fn owned(n: u32) -> IndexInput {
    IndexInput::Shards(
        (0..n)
            .map(|s| (s, HeadRead::Owned { held: true }))
            .collect(),
    )
}

// docs/specs/ebs-settings AC-13
#[test]
fn unscoped_health_is_yellow_with_the_writers_short_shards_unassigned() {
    let none = compute(Ok(3), &[], false);
    assert_eq!((none.status, none.short_shards), (Status::Green, 0));
    let short = Short {
        total: 5,
        per_index: &[],
    };
    let h = compute_with_short(Ok(3), &[], false, short);
    assert_eq!((h.status, h.short_shards), (Status::Yellow, 5));
    assert!(
        !h.satisfied(Some("green"), None, None),
        "a wait for green waits"
    );
    assert!(
        h.satisfied(Some("yellow"), None, None),
        "a wait for yellow is met"
    );
    let red = compute_with_short(Err(()), &[], false, short);
    assert_eq!(red.status, Status::Red, "red wins");
    assert!(!red.satisfied(Some("yellow"), None, None));
}

// docs/specs/ebs-settings AC-13
#[test]
fn a_scoped_index_is_yellow_only_when_its_own_shards_are_short() {
    let inputs = [
        ("a".to_owned(), owned(2)),
        ("b".to_owned(), owned(3)),
        (
            "c".to_owned(),
            IndexInput::Shards(vec![(0, HeadRead::Unreadable)]),
        ),
    ];
    let short = Short {
        total: 99,
        per_index: &[0, 2, 1],
    };
    let h = compute_with_short(Ok(1), &inputs, false, short);
    let status = |i: usize| h.indices[i].1.status;
    assert_eq!(
        (status(0), status(1), status(2)),
        (Status::Green, Status::Yellow, Status::Red)
    );
    assert_eq!(h.indices[1].1.counts.short, 2);
    assert_eq!(
        h.indices[2].1.counts.short, 0,
        "a red index takes no short count"
    );
    assert_eq!(
        (h.status, h.short_shards, h.active_shards),
        (Status::Red, 2, 5)
    );
    let only = compute_with_short(Ok(1), &inputs[..2], false, short);
    assert_eq!(
        (only.status, only.short_shards),
        (Status::Yellow, 2),
        "not the total"
    );
    let missing_entry = Short {
        total: 0,
        per_index: &[],
    };
    assert_eq!(
        compute_with_short(Ok(1), &inputs[..2], false, missing_entry).status,
        Status::Green
    );
}

// docs/specs/ebs-settings AC-13
#[test]
fn yellow_is_reported_as_its_word_and_a_wait_for_it_is_accepted() {
    assert_eq!(Status::Yellow.as_str(), "yellow");
    assert!(Status::Green < Status::Yellow && Status::Yellow < Status::Red);
    let params = Params {
        cat: false,
        cat_unsupported: None,
        wait_for_status: Some("yellow"),
        wait_for_active_shards: None,
        wait_for_events: None,
        level: "cluster",
        indexed: false,
    };
    assert_eq!(refuse(&params), None);
    let red = Params {
        wait_for_status: Some("red"),
        ..params
    };
    // Red is the lowest status: a wait for it is accepted and met at once.
    assert_eq!(refuse(&red), None);
}
