//! Tests of the projected index descriptors.

// ARITH: metadata versions stepped from recorded values and a register length, never near the bounds.
#![allow(clippy::arithmetic_side_effects, reason = "test versions and lengths")]

use std::sync::{Arc, Mutex};

use oss_blob::BlobError;
use oss_blob::state::StateStore;
use oss_format::{
    CLOSED_KEY, ChangeStripe, DescriptorRecord, EBS_FORMAT, IndexRecord, NameRecord, PLAIN_FORMAT,
    ROUTING_SHARDS, SHARED_ROUTING_SHARDS,
};
use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::wire::settings::SettingValue;

use super::super::super::catalog::marker::{RECORD_KEY, Storage};
use super::super::super::catalog::settings::{RecordStore, ServerlessSettings};
use super::super::super::catalog::{Catalog, Views};
use super::super::support::{INDEX, test_state};
use super::Projection;

const BASE: &str = "stock/";

/// Settings records by id, in memory.
#[derive(Default)]
struct Records(Mutex<Vec<(String, ServerlessSettings)>>);

impl RecordStore for Records {
    fn read(&self, id: &str) -> Result<Option<ServerlessSettings>, String> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|(i, _)| i == id)
            .map(|(_, s)| s.clone()))
    }

    fn write(&self, id: &str, settings: &ServerlessSettings) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push((id.to_owned(), settings.clone()));
        Ok(())
    }
}

/// Sets `key` on `logs` and bumps its versions as the manager would.
fn set(state: &mut ClusterState, key: &str, value: &str) {
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.settings.0.remove(key);
    index
        .settings
        .0
        .insert(key.to_owned(), SettingValue::String(value.to_owned()));
    index.version += 1;
    index.settings_version += 1;
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state.metadata.version += 1;
    state.version += 1;
}

fn marked(storage: Storage) -> ClusterState {
    let mut state = test_state(20, "rust-1", &[]);
    set(&mut state, storage.marker(), "true");
    state
}

fn views(catalog: &Catalog, state: &ClusterState) -> Arc<Views> {
    catalog.apply(state);
    catalog.views()
}

fn key() -> String {
    oss_format::descriptor_key(BASE, INDEX).unwrap()
}

/// The descriptor read, owned: its generation, then the record's bytes.
fn read(projection: &Projection) -> Option<(u64, Vec<u8>)> {
    let mut buf = vec![0u8; 1 << 20];
    projection
        .read(&key(), &mut buf)
        .unwrap()
        .map(|r| (r.generation, buf[..r.len].to_vec()))
}

/// The index record `bytes` hold, which the writer's and reader's
/// descriptor parse also takes as an index.
fn record(bytes: &[u8]) -> IndexRecord<'_> {
    assert!(matches!(
        DescriptorRecord::parse(bytes).unwrap(),
        DescriptorRecord::Index(_)
    ));
    match NameRecord::parse(bytes).unwrap() {
        NameRecord::Index(record) => record,
        other => panic!("not an index: {other:?}"),
    }
}

#[test]
fn a_marked_index_is_served_as_its_descriptor() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let state = marked(Storage::Hybrid);
    let projection = Projection::new(BASE);
    assert!(projection.apply(&views(&catalog, &state)).is_empty());
    let (generation, bytes) = read(&projection).unwrap();
    assert_ne!(generation, oss_blob::register::ABSENT_GENERATION);
    let record = record(&bytes);
    let meta = state.metadata.indices.get(INDEX).unwrap();
    assert_eq!(record.name, INDEX);
    assert_eq!(record.uuid, meta.settings.get("index.uuid").unwrap());
    assert_eq!(
        record.number_of_shards.to_string(),
        meta.settings.get("index.number_of_shards").unwrap()
    );
    assert_eq!(record.mapping_version, meta.mapping_version);
    assert_eq!(record.settings_version, meta.settings_version);
    assert!(record.mapping.as_deref().unwrap().contains("msg"));
    assert!(record.bucket.is_none() && record.unit_layout.is_none());
    assert_eq!(record.format, PLAIN_FORMAT);
    let settings: serde_json::Value = serde_json::from_slice(record.settings).unwrap();
    assert_eq!(
        settings["index.number_of_shards"],
        meta.settings.get("index.number_of_shards").unwrap()
    );
    assert_eq!(settings["index.serverless.storage.mode"], "hybrid");
    // The mapping the writer and reader parse.
    oss_doc::mapping::Mapping::from_descriptor(record.mapping.as_deref()).unwrap();
}

#[test]
fn a_generation_moves_only_with_the_descriptor_and_is_never_reused() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let mut state = marked(Storage::Hybrid);
    let projection = Projection::new(BASE);
    projection.apply(&views(&catalog, &state));
    let (first, _) = read(&projection).unwrap();
    // An unchanged index keeps its generation.
    state.version += 1;
    projection.apply(&views(&catalog, &state));
    assert_eq!(read(&projection).unwrap().0, first);
    // A settings change moves it.
    set(&mut state, "index.refresh_interval", "5s");
    projection.apply(&views(&catalog, &state));
    let (second, bytes) = read(&projection).unwrap();
    assert!(second > first);
    assert!(String::from_utf8_lossy(&bytes).contains("5s"));
    // Deleted, the register is gone; recreated, a new generation.
    let gone = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    state.metadata.version += 1;
    projection.apply(&views(&catalog, &state));
    assert!(read(&projection).is_none());
    let mut again = gone;
    again.settings.0.remove("index.uuid");
    again.settings.0.insert(
        "index.uuid".to_owned(),
        SettingValue::String("new-uuid".to_owned()),
    );
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), again);
    state.metadata.version += 1;
    projection.apply(&views(&catalog, &state));
    let (third, bytes) = read(&projection).unwrap();
    assert!(third > second);
    assert_eq!(record(&bytes).uuid, "new-uuid");
}

#[test]
fn every_write_is_refused_as_denied() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let projection = Projection::new(BASE);
    projection.apply(&views(&catalog, &marked(Storage::Hybrid)));
    let (generation, bytes) = read(&projection).unwrap();
    assert!(matches!(
        projection.swap(&key(), generation, &bytes),
        Err(BlobError::Denied)
    ));
    assert!(matches!(
        projection.create(&key(), &bytes),
        Err(BlobError::Denied)
    ));
    assert!(matches!(
        projection.delete(&key(), generation),
        Err(BlobError::Denied)
    ));
    assert_eq!(read(&projection).unwrap().0, generation);
}

#[test]
fn split_settings_are_left_out_and_ebs_is_its_own_format() {
    let records = Arc::new(Records::default());
    let pairs = vec![
        ("index.serverless.split.target".to_owned(), "4".to_owned()),
        ("index.serverless.publish.age".to_owned(), "30s".to_owned()),
    ];
    records
        .write("r1", &ServerlessSettings::new(pairs).unwrap())
        .unwrap();
    let catalog = Catalog::new(records);
    let mut state = marked(Storage::Ebs);
    set(&mut state, RECORD_KEY, "r1");
    let projection = Projection::new(BASE);
    assert!(projection.apply(&views(&catalog, &state)).is_empty());
    let (_, bytes) = read(&projection).unwrap();
    let record = record(&bytes);
    assert_eq!(record.format, EBS_FORMAT);
    let settings = String::from_utf8_lossy(record.settings).into_owned();
    assert!(
        settings.contains("index.serverless.publish.age"),
        "{settings}"
    );
    assert!(!settings.contains("index.serverless.split."), "{settings}");
}

#[test]
fn an_index_whose_record_failed_is_left_out_by_name() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let mut state = marked(Storage::Hybrid);
    set(&mut state, RECORD_KEY, "missing");
    let projection = Projection::new(BASE);
    let skipped = projection.apply(&views(&catalog, &state));
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0].name, INDEX);
    assert!(
        skipped[0].why.contains("settings record"),
        "{}",
        skipped[0].why
    );
    assert!(read(&projection).is_none());
}

#[test]
fn a_listing_pages_through_the_projected_names() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let projection = Projection::new(BASE);
    projection.apply(&views(&catalog, &marked(Storage::Hybrid)));
    let mut seen = Vec::new();
    // LIST: the projection lists in memory; no store is asked.
    let prefix = key().strip_suffix(INDEX).unwrap().to_owned();
    let page = projection
        .list(&prefix, None, 10, &mut |key, len| {
            seen.push((key.to_owned(), len))
        })
        .unwrap();
    assert_eq!((page.keys, page.truncated), (1, false));
    assert_eq!(seen[0].0, key());
    let len = read(&projection).unwrap().1.len();
    assert_eq!(seen[0].1, u64::try_from(len).unwrap() + 8);
    // LIST: the projection lists in memory; no store is asked.
    let page = projection
        .list(&prefix, Some(&key()), 10, &mut |_, _| {})
        .unwrap();
    assert_eq!(page.keys, 0);
    // LIST: the projection lists in memory; no store is asked.
    let page = projection.list("other/", None, 10, &mut |_, _| {}).unwrap();
    assert_eq!(page.keys, 0);
    // LIST: the projection lists in memory; no store is asked.
    let page = projection.list(&prefix, None, 0, &mut |_, _| {}).unwrap();
    assert_eq!((page.keys, page.truncated), (0, true));
    // A buffer too small for the descriptor is an argument error.
    let mut small = [0u8; 4];
    assert!(projection.read(&key(), &mut small).is_err());
}

/// The settings of the descriptor projected for `logs`.
fn settings_of(projection: &Projection) -> serde_json::Value {
    let (_, bytes) = read(projection).unwrap();
    serde_json::from_slice(record(&bytes).settings).unwrap()
}

/// The change stripe `logs` hashes to, as an index cache reads it: its
/// generation and the names it records.
fn stripe(projection: &Projection) -> (i64, Vec<String>) {
    let key = oss_format::change_stripe_key(BASE, oss_format::stripe_of(INDEX)).unwrap();
    let mut buf = vec![0u8; oss_format::MAX_CHANGE_STRIPE_BYTES];
    let Some(read) = projection.read(&key, &mut buf).unwrap() else {
        return (0, Vec::new());
    };
    let stripe = ChangeStripe::parse(&buf[..read.len]).unwrap();
    assert_eq!(stripe.epoch, 0);
    let names = stripe.entries.iter().map(|e| e.name.to_owned()).collect();
    (stripe.generation, names)
}

/// `logs` with `shards` shards routed by `routing` routing shards.
fn routed(shards: i32, routing: i32) -> ClusterState {
    let mut state = marked(Storage::Hybrid);
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.settings.0.remove("index.number_of_shards");
    index.settings.0.insert(
        "index.number_of_shards".to_owned(),
        SettingValue::String(shards.to_string()),
    );
    let held: Vec<i32> = index.primary_terms.keys().copied().collect();
    for shard in held {
        index.primary_terms.remove(&shard);
    }
    for shard in 0..shards {
        index.primary_terms.insert(shard, 1);
    }
    index.routing_num_shards = routing;
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state
}

#[test]
fn a_routed_index_carries_the_routing_shards_stock_routes_by() {
    // Not the default for three shards (768): only the metadata says it.
    let catalog = Catalog::new(Arc::new(Records::default()));
    let projection = Projection::new(BASE);
    assert!(
        projection
            .apply(&views(&catalog, &routed(3, 96)))
            .is_empty()
    );
    let settings = settings_of(&projection);
    assert_eq!(settings[ROUTING_SHARDS], "96");
    assert_eq!(settings[SHARED_ROUTING_SHARDS], "96");
    // One shard routes every id to it: no routing count is written.
    let catalog = Catalog::new(Arc::new(Records::default()));
    let projection = Projection::new(BASE);
    assert!(
        projection
            .apply(&views(&catalog, &routed(1, 1024)))
            .is_empty()
    );
    let one = settings_of(&projection);
    assert!(one.get(SHARED_ROUTING_SHARDS).is_none(), "{one}");
}

#[test]
fn a_closed_index_is_served_closed_and_reopened_open() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let mut state = marked(Storage::Hybrid);
    let projection = Projection::new(BASE);
    projection.apply(&views(&catalog, &state));
    assert!(settings_of(&projection).get(CLOSED_KEY).is_none());
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.state = 1;
    index.version += 1;
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state.metadata.version += 1;
    projection.apply(&views(&catalog, &state));
    assert_eq!(settings_of(&projection)[CLOSED_KEY], "true");
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    index.state = 0;
    index.version += 1;
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state.metadata.version += 1;
    projection.apply(&views(&catalog, &state));
    assert!(settings_of(&projection).get(CLOSED_KEY).is_none());
}

#[test]
fn every_descriptor_change_is_recorded_in_its_change_stripe() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let mut state = marked(Storage::Hybrid);
    let projection = Projection::new(BASE);
    assert_eq!(stripe(&projection), (0, Vec::new()));
    projection.apply(&views(&catalog, &state));
    let (created, names) = stripe(&projection);
    assert_eq!(names, vec![INDEX.to_owned()]);
    // An unchanged index moves no stripe.
    state.version += 1;
    projection.apply(&views(&catalog, &state));
    assert_eq!(stripe(&projection).0, created);
    // A settings change moves it, and so does a delete.
    set(&mut state, "index.refresh_interval", "5s");
    projection.apply(&views(&catalog, &state));
    let (changed, names) = stripe(&projection);
    assert!(changed > created);
    assert_eq!(names.last().unwrap(), INDEX);
    state.metadata.indices.remove(INDEX).unwrap();
    state.metadata.version += 1;
    projection.apply(&views(&catalog, &state));
    assert!(stripe(&projection).0 > changed);
    assert!(read(&projection).is_none());
}

#[test]
fn a_stripe_keeps_only_the_last_changes() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let mut state = marked(Storage::Hybrid);
    let projection = Projection::new(BASE);
    for step in 0..oss_format::KEPT + 3 {
        set(&mut state, "index.refresh_interval", &format!("{step}s"));
        projection.apply(&views(&catalog, &state));
    }
    let (generation, names) = stripe(&projection);
    assert_eq!(generation, i64::try_from(oss_format::KEPT + 3).unwrap());
    assert_eq!(names.len(), oss_format::KEPT);
}

#[test]
fn a_later_projection_never_reuses_an_earlier_ones_generation() {
    let catalog = Catalog::new(Arc::new(Records::default()));
    let views = views(&catalog, &marked(Storage::Hybrid));
    let earlier = Projection::new(BASE);
    earlier.apply(&views);
    std::thread::sleep(std::time::Duration::from_millis(2));
    let later = Projection::new(BASE);
    later.apply(&views);
    assert!(read(&later).unwrap().0 > read(&earlier).unwrap().0);
}
