//! The edges of range handling (docs/specs/ebs-state-role AC-29):
//! snapshots, planted faults, entries refused before they are proposed.

use oss_state::range::{RangeBug, RangeOp};
use oss_state::sim::SimDisk;
use oss_state::snapshot::{self, Meta};
use oss_state::{Kv, Op, Reply};

fn op(kv: &mut Kv, index: u64, op: Op) -> Reply {
    kv.apply_at(&op, index)
}

fn create(key: &str) -> Op {
    Op::Create {
        key: key.to_owned(),
        value: b"v".to_vec(),
        rand: 7,
    }
}

fn init(kv: &mut Kv, start: &str, end: Option<&str>) {
    let reply = op(
        kv,
        1,
        Op::Range(RangeOp::Init {
            start: start.to_owned(),
            end: end.map(str::to_owned),
        }),
    );
    assert_eq!(reply, Reply::Done);
}

fn split(at: &str, child: u64) -> Op {
    Op::Range(RangeOp::Split {
        at: at.to_owned(),
        child,
        replicas: vec![0, 1, 2],
    })
}

fn meta() -> Meta {
    Meta {
        index: 9,
        term: 2,
        digest: 5,
        members: oss_state::members::Members::bootstrap(&[0, 1, 2]),
    }
}

fn splitting(bug: RangeBug) -> Kv {
    let mut kv = Kv::new(1 << 20);
    kv.plant(bug);
    init(&mut kv, "", None);
    for k in ["a", "m", "z"] {
        assert!(matches!(op(&mut kv, 2, create(k)), Reply::Swap(_)));
    }
    assert_eq!(op(&mut kv, 3, split("m", 9)), Reply::Done);
    kv
}

#[test]
fn a_snapshot_carries_the_bounds_and_the_pending_split() {
    let kv = splitting(RangeBug::None);
    let disk = SimDisk::new(1);
    snapshot::write(disk.as_ref(), meta(), &kv, true).unwrap();
    let mut loaded = snapshot::load_newest(disk.as_ref(), 1 << 24)
        .unwrap()
        .unwrap()
        .kv;
    assert_eq!(loaded.range(), kv.range());
    assert_eq!(loaded.fingerprint(), kv.fingerprint());
    // The replica restored from it still freezes the upper half.
    assert!(matches!(
        op(&mut loaded, 10, create("n")),
        Reply::Moving { .. }
    ));
}

#[test]
fn a_snapshot_that_forgets_the_pending_split_is_caught() {
    let kv = splitting(RangeBug::PendingNotSnapshotted);
    let disk = SimDisk::new(1);
    snapshot::write(disk.as_ref(), meta(), &kv, true).unwrap();
    let mut loaded = snapshot::load_newest(disk.as_ref(), 1 << 24)
        .unwrap()
        .unwrap()
        .kv;
    // The restored replica takes a write into the frozen half, and its
    // fingerprint no longer matches the replica it was taken from.
    assert!(matches!(op(&mut loaded, 10, create("n")), Reply::Swap(_)));
    assert_ne!(loaded.fingerprint(), kv.fingerprint());
}

#[test]
fn an_unfrozen_half_changes_under_its_cut_and_no_child_is_made() {
    let mut kv = splitting(RangeBug::NoFreeze);
    assert!(matches!(op(&mut kv, 4, create("n")), Reply::Swap(_)));
    assert!(
        kv.cut_child().is_none(),
        "the cut no longer matches the entry"
    );
    let mut sound = splitting(RangeBug::None);
    assert!(matches!(
        op(&mut sound, 4, create("n")),
        Reply::Moving { .. }
    ));
    assert!(sound.cut_child().is_some());
}

#[test]
fn a_malformed_range_entry_is_refused_before_it_is_proposed() {
    let too_many = Op::Range(RangeOp::Split {
        at: "m".into(),
        child: 1,
        replicas: (0..10).collect(),
    });
    assert!(Kv::check(&too_many).is_err());
    for bad in [
        Op::Range(RangeOp::Split {
            at: "m".into(),
            child: 1,
            replicas: vec![],
        }),
        Op::Range(RangeOp::Split {
            at: "m".into(),
            child: 1,
            replicas: vec![1, 1],
        }),
        Op::Range(RangeOp::Split {
            at: String::new(),
            child: 1,
            replicas: vec![1],
        }),
        Op::Range(RangeOp::Init {
            start: "a".into(),
            end: Some(String::new()),
        }),
    ] {
        assert!(Kv::check(&bad).is_err(), "{bad:?}");
    }
    assert!(Kv::check(&split("m", 1)).is_ok());
}

#[test]
fn a_prefix_the_group_does_not_serve_is_an_error_not_an_empty_page() {
    let mut kv = Kv::new(1 << 20);
    init(&mut kv, "b", Some("x"));
    assert_eq!(op(&mut kv, 2, split("m", 9)), Reply::Done);
    let list = |kv: &Kv, p: &str| {
        kv.query(&oss_state::Query::List {
            prefix: p.into(),
            start_after: None,
            max: 10,
        })
    };
    assert!(matches!(list(&kv, "a"), Reply::WrongRange { .. }));
    assert!(matches!(list(&kv, "y"), Reply::WrongRange { .. }));
    assert!(matches!(list(&kv, "n"), Reply::Moving { .. }));
    assert!(matches!(list(&kv, "c"), Reply::Page { .. }));
    // A prefix that reaches into the range is a page, not an error.
    assert!(matches!(list(&kv, ""), Reply::Page { .. }));
    let values = |kv: &Kv, p: &str| {
        kv.query(&oss_state::Query::ListValues {
            prefix: p.into(),
            start_after: None,
            max_bytes: 1 << 20,
        })
    };
    assert!(matches!(values(&kv, "a"), Reply::WrongRange { .. }));
    assert!(matches!(values(&kv, "n"), Reply::Moving { .. }));
    assert!(matches!(values(&kv, "c"), Reply::Values { .. }));
}

#[test]
fn values_outside_the_range_or_in_its_frozen_half_are_left_out() {
    let mut kv = Kv::new(1 << 20);
    for k in ["a", "c", "n", "y"] {
        assert!(matches!(op(&mut kv, 1, create(k)), Reply::Swap(_)));
    }
    init(&mut kv, "b", Some("x"));
    assert_eq!(op(&mut kv, 2, split("m", 9)), Reply::Done);
    let Reply::Values { entries, .. } = kv.query(&oss_state::Query::ListValues {
        prefix: String::new(),
        start_after: None,
        max_bytes: 1 << 20,
    }) else {
        panic!()
    };
    let keys: Vec<&str> = entries.iter().map(|(k, _, _)| k.as_str()).collect();
    assert_eq!(keys, ["c"]);
}

#[test]
fn a_decoded_range_must_make_sense() {
    let mut kv = Kv::new(1 << 20);
    init(&mut kv, "b", Some("x"));
    let mut bytes = kv.range().encode();
    bytes[0] = 2;
    assert!(oss_state::range::RangeState::decode(&bytes).is_none());
}
