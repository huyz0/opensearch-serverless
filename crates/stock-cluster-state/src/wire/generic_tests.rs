//! Tests of the generic value codec.
use super::*;

fn every_kind() -> GenericValue {
    let s = |v: &str| GenericValue::String(v.to_owned());
    GenericValue::Map {
        tag: 9,
        entries: vec![
            ("null".into(), GenericValue::Null),
            ("s".into(), s("é€𝄞")),
            ("i".into(), GenericValue::Int(-3)),
            ("l".into(), GenericValue::Long(1 << 40)),
            ("f".into(), GenericValue::Float(2.5f32.to_bits())),
            ("d".into(), GenericValue::Double(1e300f64.to_bits())),
            ("b".into(), GenericValue::Bool(true)),
            (
                "bytes".into(),
                GenericValue::Bytes {
                    tag: 6,
                    bytes: vec![1, 2],
                },
            ),
            (
                "ref".into(),
                GenericValue::Bytes {
                    tag: 14,
                    bytes: vec![3],
                },
            ),
            (
                "bref".into(),
                GenericValue::Bytes {
                    tag: 21,
                    bytes: vec![],
                },
            ),
            (
                "list".into(),
                GenericValue::Seq {
                    tag: 7,
                    items: vec![s("a"), s("b")],
                },
            ),
            (
                "arr".into(),
                GenericValue::Seq {
                    tag: 8,
                    items: vec![],
                },
            ),
            (
                "lset".into(),
                GenericValue::Seq {
                    tag: 24,
                    items: vec![s("x")],
                },
            ),
            (
                "hset".into(),
                GenericValue::Seq {
                    tag: 25,
                    items: vec![],
                },
            ),
            (
                "hmap".into(),
                GenericValue::Map {
                    tag: 10,
                    entries: vec![("k".into(), s("v"))],
                },
            ),
            ("byte".into(), GenericValue::Byte(-1)),
            ("date".into(), GenericValue::Date(42)),
            (
                "zdt".into(),
                GenericValue::ZonedDateTime {
                    tag: 23,
                    zone: "UTC".into(),
                    millis: 7,
                },
            ),
            (
                "zdt13".into(),
                GenericValue::ZonedDateTime {
                    tag: 13,
                    zone: "Z".into(),
                    millis: -7,
                },
            ),
            ("text".into(), GenericValue::Text(b"hi".to_vec())),
            ("short".into(), GenericValue::Short(300)),
            ("ia".into(), GenericValue::IntArray(vec![1, -1])),
            ("la".into(), GenericValue::LongArray(vec![i64::MIN])),
            ("fa".into(), GenericValue::FloatArray(vec![0])),
            ("da".into(), GenericValue::DoubleArray(vec![u64::MAX])),
            (
                "big".into(),
                GenericValue::BigInteger("123456789012345678901".into()),
            ),
            ("semver".into(), GenericValue::SemverRange("~1.2.3".into())),
        ],
    }
}

#[test]
fn every_type_writes_back_to_its_bytes() {
    let value = every_kind();
    let mut buf = Vec::new();
    value.write(&mut Output::new(&mut buf, 1 << 20)).unwrap();
    let mut input = Input::new(&buf);
    let back = read_map(&mut input).unwrap();
    assert_eq!(back, value);
    assert_eq!(input.remaining(), 0);
    let mut again = Vec::new();
    back.write(&mut Output::new(&mut again, 1 << 20)).unwrap();
    assert_eq!(again, buf);
    assert_eq!(GenericValue::String("x".into()).as_str(), Some("x"));
    assert_eq!(GenericValue::Null.as_str(), None);
}

#[test]
fn unknown_tags_deep_nesting_and_non_maps_are_refused() {
    let mut registry_tag = Input::new(&[28]);
    assert!(matches!(
        GenericValue::read(&mut registry_tag),
        Err(StateError::Unsupported { .. })
    ));
    let mut deep = [7u8, 1].repeat(MAX_DEPTH.saturating_add(2));
    deep.push(0xff);
    assert!(GenericValue::read(&mut Input::new(&deep)).is_err());
    assert!(read_map(&mut Input::new(&[1, 0, 0, 0, 1])).is_err());
    assert_eq!(
        read_map(&mut Input::new(&[0xff])).unwrap(),
        GenericValue::Null
    );
    let mut neg_text = Input::new(&[15, 0xff, 0xff, 0xff, 0xff]);
    assert!(GenericValue::read(&mut neg_text).is_err());
}

#[test]
fn a_tag_its_variant_cannot_carry_is_not_written() {
    let bad = [
        GenericValue::Bytes {
            tag: 7,
            bytes: vec![],
        },
        GenericValue::Seq {
            tag: 9,
            items: vec![],
        },
        GenericValue::Map {
            tag: 7,
            entries: vec![],
        },
        GenericValue::ZonedDateTime {
            tag: 12,
            zone: String::new(),
            millis: 0,
        },
    ];
    for value in bad {
        let mut buf = Vec::new();
        assert!(
            value.write(&mut Output::new(&mut buf, 1 << 20)).is_err(),
            "{value:?}"
        );
    }
}

#[test]
fn hash_maps_and_sets_compare_without_order() {
    let s = |v: &str| GenericValue::String(v.to_owned());
    let map = |tag, keys: [&str; 2]| GenericValue::Map {
        tag,
        entries: keys.iter().map(|k| ((*k).to_owned(), s(k))).collect(),
    };
    assert_eq!(map(10, ["a", "b"]), map(10, ["b", "a"]));
    assert_ne!(map(9, ["a", "b"]), map(9, ["b", "a"]));
    assert_ne!(map(9, ["a", "b"]), map(10, ["a", "b"]));
    let set = |tag, items: [&str; 2]| GenericValue::Seq {
        tag,
        items: items.iter().map(|i| s(i)).collect(),
    };
    assert_eq!(set(25, ["a", "b"]), set(25, ["b", "a"]));
    assert_ne!(set(25, ["a", "a"]), set(25, ["a", "b"]));
    assert_ne!(set(7, ["a", "b"]), set(7, ["b", "a"]));
    assert_ne!(s("a"), GenericValue::Int(1));
}

#[test]
fn values_have_the_bytes_java_writes() {
    // writeGenericValue: tag, then the value; a string is a vint char count and its bytes.
    let cases: [(GenericValue, &[u8]); 6] = [
        (GenericValue::Null, &[0xff]),
        (GenericValue::String("ab".into()), &[0, 2, b'a', b'b']),
        (GenericValue::Int(1), &[1, 0, 0, 0, 1]),
        (GenericValue::Bool(true), &[5, 1]),
        (
            GenericValue::Seq {
                tag: 7,
                items: vec![GenericValue::Long(2)],
            },
            &[7, 1, 2, 0, 0, 0, 0, 0, 0, 0, 2],
        ),
        (
            GenericValue::Map {
                tag: 10,
                entries: vec![("k".into(), GenericValue::Short(3))],
            },
            &[10, 1, 1, b'k', 16, 0, 3],
        ),
    ];
    for (value, bytes) in cases {
        let mut buf = Vec::new();
        value.write(&mut Output::new(&mut buf, 64)).unwrap();
        assert_eq!(buf, bytes, "{value:?}");
        assert_eq!(GenericValue::read(&mut Input::new(bytes)).unwrap(), value);
    }
}

#[test]
fn nesting_at_the_limit_is_read_and_a_huge_count_reserves_little() {
    let mut deep = [7u8, 1].repeat(MAX_DEPTH);
    deep.push(0xff);
    assert!(GenericValue::read(&mut Input::new(&deep)).is_ok());
    // A list claiming a million items in a few bytes is refused before it reserves them.
    let mut huge = vec![7u8, 0xc0, 0x84, 0x3d];
    huge.extend([0xffu8; 16]);
    assert!(GenericValue::read(&mut Input::new(&huge)).is_err());
}
