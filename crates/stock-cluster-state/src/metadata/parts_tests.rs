use super::*;

fn round_trip<T: PartialEq + std::fmt::Debug>(
    value: &T,
    write: impl Fn(&T, &mut Output<'_>) -> Result<(), StateError>,
    read: impl Fn(&mut Input<'_>) -> Result<T, StateError>,
) {
    let mut buf = Vec::new();
    write(value, &mut Output::new(&mut buf, 1 << 16)).unwrap();
    let mut input = Input::new(&buf);
    assert_eq!(&read(&mut input).unwrap(), value);
    assert_eq!(input.remaining(), 0);
}

fn strings(pairs: &[(&str, &str)], tag: u8) -> StringMap {
    StringMap(GenericValue::Map {
        tag,
        entries: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), GenericValue::String((*v).to_owned())))
            .collect(),
    })
}

#[test]
fn rollover_infos_round_trip_every_condition() {
    let info = RolloverInfo {
        alias: "logs".into(),
        time: 1_700_000_000_000,
        conditions: vec![
            Condition::MaxAge(60_000),
            Condition::MaxDocs(5),
            Condition::MaxSize(1 << 30),
        ],
    };
    round_trip(&info, RolloverInfo::write, RolloverInfo::read);
}

#[test]
fn a_rollover_condition_the_server_does_not_register_is_refused() {
    let mut buf = Vec::new();
    let mut out = Output::new(&mut buf, 64);
    out.string("a").unwrap();
    out.vlong(1).unwrap();
    out.vint(1).unwrap();
    out.string("max_primary_shard_size").unwrap();
    out.long(1).unwrap();
    assert!(matches!(
        RolloverInfo::read(&mut Input::new(&buf)),
        Err(StateError::Unsupported { .. })
    ));
}

#[test]
fn string_maps_compare_without_order_or_tag_and_refuse_non_strings() {
    let a = strings(&[("a", "1"), ("b", "2")], 9);
    round_trip(&a, StringMap::write, StringMap::read);
    assert_eq!(a, strings(&[("b", "2"), ("a", "1")], 10));
    assert_ne!(a, strings(&[("a", "1")], 9));
    assert_ne!(a, strings(&[("a", "1"), ("b", "3")], 9));

    let bad = GenericValue::Map {
        tag: 9,
        entries: vec![("a".into(), GenericValue::Int(1))],
    };
    let mut buf = Vec::new();
    bad.write(&mut Output::new(&mut buf, 64)).unwrap();
    assert!(StringMap::read(&mut Input::new(&buf)).is_err());

    let mut buf = Vec::new();
    GenericValue::Null
        .write(&mut Output::new(&mut buf, 64))
        .unwrap();
    assert!(StringMap::read(&mut Input::new(&buf)).is_err());
    assert!(StringMap(GenericValue::Null).entries().is_empty());
}

#[test]
fn a_string_map_diff_deletes_then_sets_and_writes_a_hash_map() {
    let diff = StringMapDiff {
        deletes: vec!["a".into()],
        upserts: vec![("b".into(), "3".into()), ("c".into(), "4".into())],
    };
    round_trip(&diff, StringMapDiff::write, StringMapDiff::read);
    let after = diff.apply(&strings(&[("a", "1"), ("b", "2")], 9));
    assert_eq!(after, strings(&[("b", "3"), ("c", "4")], 10));
    assert!(matches!(after.0, GenericValue::Map { tag: 10, .. }));
}

#[test]
fn contexts_round_trip_with_and_without_a_version() {
    let with = Context {
        name: "metrics".into(),
        version: Some("1".into()),
        params: GenericValue::Map {
            tag: 9,
            entries: vec![("k".into(), GenericValue::String("v".into()))],
        },
    };
    round_trip(&with, Context::write, Context::read);
    let without = Context {
        name: "x".into(),
        version: None,
        params: GenericValue::Null,
    };
    round_trip(&without, Context::write, Context::read);
}

#[test]
fn a_split_record_round_trips_with_children() {
    let range = |shard_id, start, end| ShardRange {
        shard_id,
        start,
        end,
    };
    let mut parent_to_children = Map::new();
    parent_to_children.insert(1, vec![range(3, 0, 9), range(4, 10, 20)]);
    let split = SplitShardsMetadata {
        root_children: vec![None, Some(vec![range(2, -5, 5)])],
        max_shard_id: 4,
        in_progress: Set::from_vec(vec![1]),
        active: Set::from_vec(vec![0, 2]),
        parent_to_children,
    };
    round_trip(
        &split,
        SplitShardsMetadata::write,
        SplitShardsMetadata::read,
    );
}
