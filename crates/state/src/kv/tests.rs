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
