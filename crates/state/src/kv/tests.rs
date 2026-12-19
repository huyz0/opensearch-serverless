use super::*;
use oss_blob::register::ABSENT_GENERATION;

fn create(kv: &mut Kv, key: &str, value: &[u8], rand: u64) -> Reply {
    kv.apply(&Op::Create {
        key: key.into(),
        value: value.to_vec(),
        rand,
    })
}

fn applied(r: Reply) -> u64 {
    match r {
        Reply::Swap(SwapOutcome::Applied(g)) => g,
        other => panic!("{other:?}"),
    }
}

#[test]
fn create_swap_delete_follow_the_register_contract() {
    let mut kv = Kv::new(1 << 20);
    assert!(kv.is_empty());
    let g = applied(create(&mut kv, "a", b"1", 5));
    assert_eq!(
        create(&mut kv, "a", b"2", 6),
        Reply::Swap(SwapOutcome::Conflict(Some(g)))
    );
    let swap = |kv: &mut Kv, expected| {
        kv.apply(&Op::Swap {
            key: "a".into(),
            expected,
            value: b"3".to_vec(),
            rand: 7,
        })
    };
    assert_eq!(
        swap(&mut kv, g + 5),
        Reply::Swap(SwapOutcome::Conflict(Some(g)))
    );
    assert_eq!(applied(swap(&mut kv, g)), g + 1);
    let del = |kv: &mut Kv, expected| {
        kv.apply(&Op::Delete {
            key: "a".into(),
            expected,
        })
    };
    assert_eq!(del(&mut kv, g), Reply::Deleted(false));
    assert_eq!(del(&mut kv, g + 1), Reply::Deleted(true));
    assert!(kv.is_empty());
    assert_eq!(kv.bytes(), 0);
    // A swap from absent creates, with the draw it carries.
    let from_absent = applied(swap(&mut kv, ABSENT_GENERATION));
    assert!(from_absent >= 1 << 32);
    assert_eq!(kv.apply(&Op::Noop), Reply::Done);
}

#[test]
fn the_same_draw_gives_the_same_generation_on_every_replica() {
    let (mut a, mut b) = (Kv::new(1 << 20), Kv::new(1 << 20));
    assert_eq!(
        applied(create(&mut a, "k", b"v", 42)),
        applied(create(&mut b, "k", b"v", 42))
    );
}

#[test]
fn bad_keys_long_values_and_a_full_store_are_refused_without_a_change() {
    let mut kv = Kv::new(10 + ENTRY_OVERHEAD);
    assert!(matches!(create(&mut kv, "", b"v", 1), Reply::Refused(_)));
    assert!(matches!(
        create(&mut kv, "k", &vec![0; MAX_REGISTER_VALUE + 1], 1),
        Reply::Refused(_)
    ));
    assert!(matches!(
        create(&mut kv, "key", &[0; 20], 1),
        Reply::Refused(why) if why.contains("full")
    ));
    assert!(kv.is_empty());
    let g = applied(create(&mut kv, "k", b"123456789", 1));
    assert!(matches!(
        kv.apply(&Op::Swap {
            key: "k".into(),
            expected: g,
            value: vec![0; 40],
            rand: 1
        }),
        Reply::Refused(_)
    ));
    let max = Op::Swap {
        key: "k".into(),
        expected: i64::MAX as u64,
        value: Vec::new(),
        rand: 1,
    };
    assert!(matches!(
        kv.apply(&max),
        Reply::Swap(SwapOutcome::Conflict(_))
    ));
    let _ = Kv::check(&max);
    assert!(Op::Noop.bytes() > 0 && Op::Noop.fingerprint() != max.fingerprint());
}

#[test]
fn queries_page_in_byte_order() {
    let mut kv = Kv::new(1 << 20);
    for k in ["p/a", "p/b", "p/c", "q/a"] {
        applied(create(&mut kv, k, b"x", 1));
    }
    let page = kv.query(&Query::List {
        prefix: "p/".into(),
        start_after: None,
        max: 2,
    });
    assert_eq!(
        page,
        Reply::Page {
            keys: vec![("p/a".into(), 9), ("p/b".into(), 9)],
            truncated: true
        }
    );
    let page = kv.query(&Query::List {
        prefix: "p/".into(),
        start_after: Some("p/b".into()),
        max: 10,
    });
    assert_eq!(
        page,
        Reply::Page {
            keys: vec![("p/c".into(), 9)],
            truncated: false
        }
    );
    assert!(matches!(
        kv.query(&Query::List {
            prefix: "p/".into(),
            start_after: None,
            max: 0
        }),
        Reply::Refused(_)
    ));
    assert!(matches!(
        kv.query(&Query::Get { key: String::new() }),
        Reply::Refused(_)
    ));
    assert_eq!(
        kv.query(&Query::Get { key: "zz".into() }),
        Reply::Value(None)
    );
}

fn values(kv: &Kv, prefix: &str, after: Option<&str>, max_bytes: u64) -> Reply {
    kv.query(&Query::ListValues {
        prefix: prefix.into(),
        start_after: after.map(str::to_owned),
        max_bytes,
    })
}

#[test]
fn values_come_in_byte_order_in_pages_cut_by_bytes() {
    let mut kv = Kv::new(1 << 20);
    let ga = applied(create(&mut kv, "p/a", b"one", 1));
    let gb = applied(create(&mut kv, "p/b", b"two", 2));
    let gc = applied(create(&mut kv, "p/c", b"three", 3));
    applied(create(&mut kv, "q/a", b"x", 4));
    // Each of the first two is 6 bytes of key and value: a bound of 7 is
    // crossed by the second, which still comes.
    assert_eq!(
        values(&kv, "p/", None, 7),
        Reply::Values {
            entries: vec![
                ("p/a".into(), ga, b"one".to_vec()),
                ("p/b".into(), gb, b"two".to_vec()),
            ],
            truncated: true
        }
    );
    assert_eq!(
        values(&kv, "p/", Some("p/b"), 1),
        Reply::Values {
            entries: vec![("p/c".into(), gc, b"three".to_vec())],
            truncated: false
        }
    );
    // A bound of 0 still takes one register.
    let Reply::Values { entries, truncated } = values(&kv, "p/", None, 0) else {
        panic!()
    };
    assert_eq!((entries.len(), truncated), (1, true));
    assert_eq!(
        values(&kv, "z/", None, 100),
        Reply::Values {
            entries: Vec::new(),
            truncated: false
        }
    );
}

#[test]
fn a_page_of_values_holds_at_most_a_listing_page_and_its_byte_bound() {
    let mut kv = Kv::new(64 << 20);
    let count = oss_blob::store::MAX_LIST_KEYS.saturating_add(5);
    for i in 0..count {
        applied(create(&mut kv, &format!("k/{i:05}"), b"", 1));
    }
    let Reply::Values { entries, truncated } = values(&kv, "k/", None, u64::MAX) else {
        panic!()
    };
    assert_eq!(entries.len(), oss_blob::store::MAX_LIST_KEYS);
    assert!(truncated);
    // A large bound is clamped: two 3 MiB values cross the 4 MiB page.
    let big = vec![7_u8; 3 << 20];
    for k in ["v/a", "v/b", "v/c"] {
        applied(create(&mut kv, k, &big, 1));
    }
    let Reply::Values { entries, truncated } = values(&kv, "v/", None, u64::MAX) else {
        panic!()
    };
    assert_eq!(entries.len(), 2);
    assert!(truncated);
}

#[test]
fn a_copy_of_the_registers_shares_every_value() {
    let mut kv = Kv::new(1 << 20);
    assert!(kv.load("a", 1, &[7; 64]));
    assert!(kv.load("b", 2, &[8; 64]));
    let copy = kv.clone();
    for key in ["a", "b"] {
        let (ours, theirs) = (&kv.registers[key].1, &copy.registers[key].1);
        assert!(std::sync::Arc::ptr_eq(ours, theirs), "{key} was copied");
    }
}
