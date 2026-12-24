use super::*;

fn encode(value: &GenericValue) -> Vec<u8> {
    let mut buf = Vec::new();
    value.write(&mut Output::new(&mut buf, 1 << 16)).unwrap();
    buf
}

fn round_trip(value: &GenericValue) -> Vec<u8> {
    let buf = encode(value);
    let mut input = Input::new(&buf);
    assert_eq!(&GenericValue::read(&mut input).unwrap(), value);
    assert_eq!(input.remaining(), 0, "{value:?}");
    buf
}

fn every_type() -> GenericValue {
    use GenericValue as G;
    G::Map {
        ordered: true,
        entries: vec![
            ("null".into(), G::Null),
            ("s".into(), G::String("héllo".into())),
            ("i".into(), G::Int(-7)),
            ("l".into(), G::Long(1 << 40)),
            ("f".into(), G::Float(1.5)),
            ("d".into(), G::Double(-2.25)),
            ("b".into(), G::Bool(true)),
            ("ba".into(), G::ByteArray(vec![1, 2, 3])),
            ("list".into(), G::List(vec![G::Int(1), G::Null])),
            ("arr".into(), G::Array(vec![G::Bool(false)])),
            (
                "hash".into(),
                G::Map {
                    ordered: false,
                    entries: vec![("k".into(), G::Long(2))],
                },
            ),
            ("byte".into(), G::Byte(-1)),
            ("date".into(), G::Date(1_700_000_000_000)),
            (
                "zdt".into(),
                G::ZonedDateTime {
                    tag: 23,
                    zone: "Europe/Paris".into(),
                    millis: 5,
                },
            ),
            (
                "zdt13".into(),
                G::ZonedDateTime {
                    tag: 13,
                    zone: "UTC".into(),
                    millis: -5,
                },
            ),
            ("bref".into(), G::BytesReference(vec![9; 4])),
            ("text".into(), G::Text(b"txt".to_vec())),
            ("short".into(), G::Short(-300)),
            ("ia".into(), G::IntArray(vec![1, -1])),
            ("la".into(), G::LongArray(vec![i64::MIN])),
            ("fa".into(), G::FloatArray(vec![0.5])),
            ("da".into(), G::DoubleArray(vec![f64::MAX])),
            ("bytesref".into(), G::BytesRef(b"ab".to_vec())),
            (
                "set".into(),
                G::Set {
                    ordered: true,
                    items: vec![G::String("x".into())],
                },
            ),
            (
                "hset".into(),
                G::Set {
                    ordered: false,
                    items: vec![],
                },
            ),
            ("big".into(), G::BigInteger("18446744073709551616".into())),
            ("semver".into(), G::SemverRange("~3.10.0".into())),
            (
                "geo".into(),
                G::GeoPoint {
                    lat: 1.5,
                    lon: -2.0,
                },
            ),
            ("avg".into(), G::ScriptedAvg { sum: 3.0, count: 2 }),
        ],
    }
}

#[test]
fn every_type_round_trips_with_its_type_byte() {
    let bytes = round_trip(&every_type());
    assert_eq!(bytes[0], 9);
    assert_eq!(encode(&GenericValue::Null), [0xff]);
    assert_eq!(encode(&GenericValue::Int(1)), [1, 0, 0, 0, 1]);
    assert_eq!(encode(&GenericValue::Short(-2)), [16, 0xff, 0xfe]);
    assert_eq!(encode(&GenericValue::Byte(-2)), [11, 0xfe]);
    assert_eq!(encode(&GenericValue::Float(1.0)), [3, 0x3f, 0x80, 0, 0]);
    assert_eq!(
        encode(&GenericValue::Text(b"a".to_vec())),
        [15, 0, 0, 0, 1, b'a']
    );
    for (value, tag) in [
        (GenericValue::List(vec![]), 7),
        (GenericValue::Array(vec![]), 8),
        (
            GenericValue::Map {
                ordered: false,
                entries: vec![],
            },
            10,
        ),
        (
            GenericValue::Set {
                ordered: false,
                items: vec![],
            },
            25,
        ),
        (
            GenericValue::Set {
                ordered: true,
                items: vec![],
            },
            24,
        ),
        (GenericValue::BytesRef(vec![]), 21),
        (GenericValue::BytesReference(vec![]), 14),
        (GenericValue::ByteArray(vec![]), 6),
        (GenericValue::Date(0), 12),
        (GenericValue::BigInteger("1".into()), 26),
    ] {
        assert_eq!(round_trip(&value)[0], tag, "{value:?}");
    }
}

#[test]
fn a_type_id_not_ported_is_refused_by_number() {
    for (tag, name) in [(29u8, "29"), (0xfe, "-2"), (100, "100")] {
        assert_eq!(
            GenericValue::read(&mut Input::new(&[tag, 0, 0])).unwrap_err(),
            Error::unsupported("a generic value type", name)
        );
    }
}

#[test]
fn nesting_past_the_bound_is_refused() {
    let mut deep = [7u8, 1].repeat(MAX_DEPTH + 1);
    deep.push(0xff);
    assert_eq!(
        GenericValue::read(&mut Input::new(&deep)).unwrap_err(),
        Error::malformed("a generic value", "nested past 64")
    );
    let mut ok = [7u8, 1].repeat(MAX_DEPTH);
    ok.push(0xff);
    assert!(GenericValue::read(&mut Input::new(&ok)).is_ok());
}

#[test]
fn a_negative_text_length_is_malformed() {
    assert_eq!(
        GenericValue::read(&mut Input::new(&[15, 0xff, 0xff, 0xff, 0xff])).unwrap_err(),
        Error::malformed("a text", "a negative length")
    );
}

#[test]
fn a_count_past_the_bytes_left_is_refused_and_no_prefix_panics() {
    // A list claiming 1,000,000 items in 3 bytes.
    assert!(GenericValue::read(&mut Input::new(&[7, 0xc0, 0x84, 0x3d])).is_err());
    assert!(GenericValue::read(&mut Input::new(&[18, 2, 0, 0, 0, 0, 0, 0, 0, 0])).is_err());
    let bytes = encode(&every_type());
    for end in 0..bytes.len() {
        assert!(
            GenericValue::read(&mut Input::new(&bytes[..end])).is_err(),
            "{end}"
        );
    }
}

#[test]
fn any_nan_is_written_as_the_canonical_nan() {
    let odd = f32::from_bits(0x7fc0_0001);
    assert_eq!(encode(&GenericValue::Float(odd)), [3, 0x7f, 0xc0, 0, 0]);
    let odd = f64::from_bits(0x7ff8_0000_0000_0001);
    assert_eq!(
        encode(&GenericValue::Double(odd)),
        [4, 0x7f, 0xf8, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(encode(&GenericValue::Double(1.0))[1], 0x3f);
    assert_eq!(encode(&GenericValue::Float(-0.0)), [3, 0x80, 0, 0, 0]);
}
