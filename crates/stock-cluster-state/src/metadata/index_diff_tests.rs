use super::*;
use crate::metadata::alias::CompressedXContent;
use crate::metadata::parts::{Condition, ShardRange};
use crate::wire::generic::GenericValue;
use crate::wire::settings::SettingValue;

fn strings(pairs: &[(&str, &str)]) -> StringMap {
    StringMap(GenericValue::Map {
        tag: 9,
        entries: pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), GenericValue::String((*v).to_owned())))
            .collect(),
    })
}

fn bytes(write: impl FnOnce(&mut Output<'_>) -> Result<(), StateError>) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, 1 << 16)).unwrap();
    buf
}

/// An index with every optional part set.
fn index() -> IndexMetadata {
    let mut settings = Settings::default();
    settings.0.insert(
        "index.number_of_shards".into(),
        SettingValue::String("1".into()),
    );
    let mut mappings = Map::new();
    mappings.insert(
        "_doc".into(),
        MappingMetadata {
            type_name: "_doc".into(),
            source: CompressedXContent {
                crc32: 7,
                bytes: vec![1, 2, 3],
            },
            routing_required: false,
        },
    );
    let mut custom_data = Map::new();
    custom_data.insert("ccr".into(), strings(&[("leader", "a")]));
    let mut in_sync = Map::new();
    in_sync.insert(0, Set::from_vec(vec!["id0".to_owned()]));
    let mut rollover_infos = Map::new();
    rollover_infos.insert(
        "logs".into(),
        RolloverInfo {
            alias: "logs".into(),
            time: 5,
            conditions: vec![Condition::MaxDocs(1)],
        },
    );
    let mut primary_terms = Map::new();
    primary_terms.insert(0, 3);
    IndexMetadata {
        name: "i".into(),
        version: 4,
        mapping_version: 2,
        settings_version: 1,
        aliases_version: 1,
        routing_num_shards: 1,
        state: 0,
        settings,
        mappings,
        aliases: Map::new(),
        custom_data,
        in_sync_allocation_ids: in_sync,
        rollover_infos,
        system: false,
        context: Some(Context {
            name: "c".into(),
            version: None,
            params: GenericValue::Null,
        }),
        ingestion_paused: Some(true),
        split_shards: SplitShardsMetadata {
            root_children: vec![Some(vec![ShardRange {
                shard_id: 1,
                start: 0,
                end: 9,
            }])],
            max_shard_id: 1,
            ..SplitShardsMetadata::default()
        },
        primary_terms,
    }
}

fn diff() -> IndexMetadataDiff {
    let before = index();
    IndexMetadataDiff {
        name: before.name.clone(),
        routing_num_shards: 1,
        version: 5,
        mapping_version: 2,
        settings_version: 1,
        aliases_version: 1,
        state: 1,
        settings: before.settings.clone(),
        mappings: MapDiff {
            deletes: vec!["_doc".into()],
            diffs: vec![],
            upserts: vec![],
        },
        aliases: MapDiff {
            deletes: vec![],
            diffs: vec![],
            upserts: vec![],
        },
        custom_data: MapDiff {
            deletes: vec![],
            diffs: vec![(
                "ccr".into(),
                StringMapDiff {
                    deletes: vec![],
                    upserts: vec![("follower".into(), "b".into())],
                },
            )],
            upserts: vec![("other".into(), strings(&[("k", "v")]))],
        },
        in_sync_allocation_ids: MapDiff {
            deletes: vec![],
            diffs: vec![],
            upserts: vec![(0, Set::from_vec(vec!["id1".to_owned()]))],
        },
        rollover_infos: MapDiff {
            deletes: vec!["logs".into()],
            diffs: vec![],
            upserts: vec![],
        },
        system: true,
        context: None,
        ingestion_paused: Some(false),
        split_shards: CompleteDiff(None),
        primary_terms: before.primary_terms.clone(),
    }
}

#[test]
fn an_index_with_every_part_round_trips() {
    let index = index();
    let buf = bytes(|o| index.write(o));
    let mut input = Input::new(&buf);
    assert_eq!(IndexMetadata::read(&mut input).unwrap(), index);
    assert_eq!(input.remaining(), 0);
}

#[test]
fn a_diff_of_every_part_round_trips_and_applies() {
    let diff = diff();
    let buf = bytes(|o| diff.write(o));
    let mut input = Input::new(&buf);
    assert_eq!(IndexMetadataDiff::read(&mut input).unwrap(), diff);
    assert_eq!(input.remaining(), 0);

    let after = diff.apply(&index()).unwrap();
    assert!(after.mappings.is_empty() && after.rollover_infos.is_empty());
    assert_eq!(
        after.custom_data.get("other").unwrap(),
        &strings(&[("k", "v")])
    );
    assert_eq!(
        after.custom_data.get("ccr").unwrap(),
        &strings(&[("leader", "a"), ("follower", "b")])
    );
    assert_eq!(
        after.in_sync_allocation_ids.get(&0).unwrap(),
        &Set::from_vec(vec!["id1".to_owned()])
    );
    assert_eq!(
        (
            after.state,
            after.system,
            after.context,
            after.ingestion_paused
        ),
        (1, true, None, Some(false))
    );
    assert_eq!(after.split_shards, index().split_shards);
}

#[test]
fn a_custom_data_diff_for_a_missing_key_is_refused() {
    let mut before = index();
    before.custom_data = Map::new();
    assert!(matches!(
        diff().apply(&before),
        Err(StateError::DiffMismatch { .. })
    ));
}

#[test]
fn in_sync_ids_change_only_by_upsert() {
    assert!(InSync.read_diff(&mut Input::new(&[]), &0).is_err());
    assert!(
        InSync
            .write_diff(&mut Output::new(&mut Vec::new(), 8), &())
            .is_err()
    );
    assert!(InSync.apply(&(), None).is_err());
}
