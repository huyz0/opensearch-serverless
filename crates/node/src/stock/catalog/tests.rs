//! The stock catalog over recorded 3.10.0 states
//! (`crates/stock-cluster-state/tests/fixtures/README.md`), with markers
//! planted where a recording has none.

// ARITH: test counters and metadata versions stepped from recorded values, never near i64::MAX.
#![allow(clippy::arithmetic_side_effects, reason = "test counters and versions")]

use std::path::Path;
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_stock_cluster_state::metadata::index::IndexMetadata;
use oss_stock_cluster_state::{ClusterState, SettingValue, WireCtx};
use oss_transport::version::WireVersion;

use super::marker::{MarkerError, Storage};
use super::settings::{BucketRecords, RecordStore, ServerlessSettings};
use super::view::Record;
use super::{Applied, Catalog, CatalogError};

#[allow(clippy::disallowed_methods, reason = "a test reads its fixture whole")]
pub(super) fn recorded(set: &str, stem: &str) -> ClusterState {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../stock-cluster-state/tests/fixtures/3.10.0")
        .join(set)
        .join(format!("{stem}.bin"));
    let bytes = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let customs = oss_stock_cluster_state::customs::registry();
    ClusterState::from_bytes(&bytes, &WireCtx::new(WireVersion::SHELL, &customs).unwrap()).unwrap()
}

/// Records in memory, counting reads and writes.
#[derive(Default)]
pub(super) struct Records {
    pub(super) held: Mutex<Vec<(String, ServerlessSettings)>>,
    pub(super) reads: Mutex<usize>,
}

impl RecordStore for Records {
    fn read(&self, uuid: &str) -> Result<Option<ServerlessSettings>, String> {
        *self.reads.lock().unwrap() += 1;
        Ok(self
            .held
            .lock()
            .unwrap()
            .iter()
            .find(|(u, _)| u == uuid)
            .map(|(_, s)| s.clone()))
    }

    fn write(&self, uuid: &str, settings: &ServerlessSettings) -> Result<(), String> {
        let mut held = self.held.lock().unwrap();
        held.retain(|(u, _)| u != uuid);
        held.push((uuid.to_owned(), settings.clone()));
        Ok(())
    }
}

/// Changes the index `name` of `state` with `change`, then bumps the
/// metadata versions as the manager would.
pub(super) fn edit(state: &mut ClusterState, name: &str, change: impl FnOnce(&mut IndexMetadata)) {
    let mut index = Arc::unwrap_or_clone(state.metadata.indices.remove(name).unwrap());
    change(&mut index);
    index.version += 1;
    state.metadata.indices.insert(name.to_owned(), index);
    state.metadata.version += 1;
    state.version += 1;
}

pub(super) fn set(index: &mut IndexMetadata, key: &str, value: &str) {
    index.settings.0.remove(key);
    index
        .settings
        .0
        .insert(key.to_owned(), SettingValue::String(value.to_owned()));
}

pub(super) fn mark(state: &mut ClusterState, name: &str, storage: Storage) {
    edit(state, name, |index| {
        set(index, storage.marker(), "true");
        index.settings_version += 1;
    });
}

/// The single-node recording's last state holding `logs` with its `msg`
/// mapping and two shards.
/// Names the record `id` on the index `name`, as a settings update would.
pub(super) fn name_record(state: &mut ClusterState, name: &str, id: &str) {
    edit(state, name, |index| {
        set(index, super::marker::RECORD_KEY, id);
        index.settings_version += 1;
    });
}

pub(super) fn logs_state() -> ClusterState {
    recorded("single-node", "state-15")
}

pub(super) fn catalog() -> (Catalog, Arc<Records>) {
    let records = Arc::new(Records::default());
    (
        Catalog::new(Arc::clone(&records) as Arc<dyn RecordStore>),
        records,
    )
}

#[test]
fn recorded_stock_states_have_no_serverless_index_and_read_nothing() {
    let (catalog, records) = catalog();
    for stem in ["state-5", "state-10", "state-15", "state-16"] {
        let applied = catalog.apply(&recorded("single-node", stem));
        assert_eq!(applied, Applied::default(), "{stem}");
    }
    for v in 2..=53 {
        let applied = catalog.apply(&recorded("three-nodes", &format!("state-{v}")));
        assert!(
            applied.failures.is_empty() && applied.changed.is_empty(),
            "state-{v}"
        );
    }
    assert_eq!(catalog.views().len(), 0);
    assert_eq!(*records.reads.lock().unwrap(), 0);
}

#[test]
fn a_marked_index_maps_to_its_view() {
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    let (catalog, records) = catalog();
    let applied = catalog.apply(&state);
    assert_eq!(applied.changed, vec!["logs".to_owned()]);
    assert!(applied.failures.is_empty(), "{:?}", applied.failures);
    let views = catalog.views();
    let view = views.get("logs").unwrap();
    let index = state.metadata.indices.get("logs").unwrap();
    assert_eq!(view.uuid, index.settings.get("index.uuid").unwrap());
    assert!(std::ptr::eq(
        view.as_ref(),
        views.by_uuid(&view.uuid).unwrap().as_ref()
    ));
    assert_eq!(view.storage, Storage::Hybrid);
    assert_eq!(
        view.storage.caps(),
        oss_format::EngineCaps::of_settings(br#"{"index.serverless.storage.mode":"hybrid"}"#)
    );
    assert_eq!(view.shards, 2);
    assert_eq!(view.replicas, 1);
    assert_eq!(view.open, index.state == 0);
    assert_eq!(
        view.primary_terms,
        vec![
            *index.primary_terms.get(&0).unwrap(),
            *index.primary_terms.get(&1).unwrap()
        ]
    );
    for shard in 0..2 {
        let ids = index
            .in_sync_allocation_ids
            .get(&shard)
            .map(|s| s.as_slice().to_vec())
            .unwrap_or_default();
        assert_eq!(view.in_sync[usize::try_from(shard).unwrap()], ids);
    }
    assert!(
        view.mapping.json.contains("\"msg\""),
        "{}",
        view.mapping.json
    );
    assert!(view.mapping.mapping.get("msg").is_some());
    assert_eq!(view.record, Record::None);
    assert_eq!(
        view.settings.get("index.serverless.storage.mode"),
        Some("hybrid")
    );
    assert_eq!(view.settings.get("index.number_of_shards"), Some("2"));
    assert_eq!(
        *records.reads.lock().unwrap(),
        0,
        "an index naming no record reads none"
    );
    // Other indices stay stock.
    assert_eq!(views.len(), 1);
}

#[test]
fn an_ebs_marker_maps_to_ebs() {
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Ebs);
    let (catalog, _) = catalog();
    catalog.apply(&state);
    let view = Arc::clone(catalog.views().get("logs").unwrap());
    assert_eq!(view.storage, Storage::Ebs);
    assert_eq!(
        view.storage.caps(),
        oss_format::EngineCaps::of_settings(br#"{"index.serverless.storage.mode":"ebs"}"#)
    );
    assert_eq!(
        view.settings.get("index.serverless.storage.mode"),
        Some("ebs")
    );
}

#[test]
fn each_recorded_state_after_the_marker_maps_to_its_own_view() {
    // The recording adds a field to `logs` between its states: each view
    // carries the mapping of the state it was built from.
    let (catalog, _) = catalog();
    let mut fields_seen = Vec::new();
    for v in 2..=16 {
        let mut state = recorded("single-node", &format!("state-{v}"));
        if !state.metadata.indices.contains_key("logs") {
            continue;
        }
        mark(&mut state, "logs", Storage::Hybrid);
        let applied = catalog.apply(&state);
        assert!(
            applied.failures.is_empty(),
            "state-{v}: {:?}",
            applied.failures
        );
        let view = Arc::clone(catalog.views().get("logs").unwrap());
        let index = state.metadata.indices.get("logs").unwrap();
        assert_eq!(view.version, index.version);
        assert_eq!(view.mapping_version, index.mapping_version);
        assert_eq!(
            view.settings.get("index.blocks.write"),
            index.settings.get("index.blocks.write")
        );
        fields_seen.push(view.mapping.mapping.len());
    }
    assert!(fields_seen.len() > 3, "{fields_seen:?}");
    assert!(
        fields_seen.windows(2).any(|w| w[1] > w[0]),
        "the mapping update shows: {fields_seen:?}"
    );
}

#[test]
fn a_removed_marker_is_refused_by_name_and_the_index_stays_serverless() {
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    let (catalog, _) = catalog();
    catalog.apply(&state);
    edit(&mut state, "logs", |index| {
        index.settings.0.remove(Storage::Hybrid.marker());
        index.settings_version += 1;
    });
    let applied = catalog.apply(&state);
    assert_eq!(
        applied.failures,
        vec![CatalogError::MarkerRemoved {
            index: "logs".to_owned(),
            storage: Storage::Hybrid
        }]
    );
    let message = applied.failures[0].to_string();
    assert!(message.contains("[logs]"), "{message}");
    assert!(message.contains(Storage::Hybrid.marker()), "{message}");
    assert!(message.contains("never becomes stock"), "{message}");
    assert_eq!(
        catalog.views().get("logs").unwrap().storage,
        Storage::Hybrid
    );
    // Each later state refuses it again; it stays hybrid, and its fencing
    // data still follows the state.
    edit(&mut state, "logs", |index| {
        index.primary_terms.insert(0, 99)
    });
    assert_eq!(catalog.apply(&state).failures.len(), 1);
    let view = Arc::clone(catalog.views().get("logs").unwrap());
    assert_eq!((view.storage, view.primary_terms[0]), (Storage::Hybrid, 99));
}

#[test]
fn a_changed_marker_is_refused_and_the_mode_kept() {
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    let (catalog, _) = catalog();
    catalog.apply(&state);
    edit(&mut state, "logs", |index| {
        index.settings.0.remove(Storage::Hybrid.marker());
        set(index, Storage::Ebs.marker(), "true");
    });
    let applied = catalog.apply(&state);
    assert_eq!(
        applied.failures,
        vec![CatalogError::MarkerChanged {
            index: "logs".to_owned(),
            storage: Storage::Hybrid,
            marked: Storage::Ebs
        }]
    );
    assert_eq!(
        catalog.views().get("logs").unwrap().storage,
        Storage::Hybrid
    );
}

#[test]
fn malformed_markers_are_refused_by_name() {
    let cases: [(&[(&str, &str)], MarkerError); 3] = [
        (
            &[(
                "index.routing.allocation.require.oss_storage_hybrid",
                "false",
            )],
            MarkerError::NotTrue(Storage::Hybrid.marker()),
        ),
        (
            &[("index.routing.allocation.require.oss_storage_cold", "true")],
            MarkerError::UnknownMarker(
                "index.routing.allocation.require.oss_storage_cold".to_owned(),
            ),
        ),
        (
            &[
                (
                    "index.routing.allocation.require.oss_storage_hybrid",
                    "true",
                ),
                ("index.routing.allocation.require.oss_storage_ebs", "true"),
            ],
            MarkerError::Both,
        ),
    ];
    for (settings, why) in cases {
        let mut state = logs_state();
        edit(&mut state, "logs", |index| {
            for (k, v) in settings {
                set(index, k, v);
            }
        });
        let (catalog, records) = catalog();
        let applied = catalog.apply(&state);
        assert_eq!(
            applied.failures,
            vec![CatalogError::Marker {
                index: "logs".to_owned(),
                why: why.clone()
            }]
        );
        assert!(applied.failures[0].to_string().contains("[logs]"));
        assert_eq!(catalog.views().len(), 0);
        assert_eq!(*records.reads.lock().unwrap(), 0);
    }
}

#[test]
fn a_deleted_index_is_removed_by_uuid_even_when_its_name_returns_in_the_same_state() {
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    let (catalog, _) = catalog();
    catalog.apply(&state);
    let old = Arc::clone(catalog.views().get("logs").unwrap());
    // Deleted and created again under the name before this node applied a
    // state: one state shows the new UUID.
    edit(&mut state, "logs", |index| {
        set(index, "index.uuid", "anotherUuid0000000000A")
    });
    let applied = catalog.apply(&state);
    assert_eq!(applied.removed, vec![("logs".to_owned(), old.uuid.clone())]);
    assert_eq!(applied.changed, vec!["logs".to_owned()]);
    assert!(catalog.views().by_uuid(&old.uuid).is_none());
    assert_eq!(
        catalog.views().get("logs").unwrap().uuid,
        "anotherUuid0000000000A"
    );
    // Created again as a stock index: removed, no error.
    edit(&mut state, "logs", |index| {
        set(index, "index.uuid", "thirdUuid000000000000A");
        index.settings.0.remove(Storage::Hybrid.marker());
    });
    let applied = catalog.apply(&state);
    assert_eq!(
        applied.removed,
        vec![("logs".to_owned(), "anotherUuid0000000000A".to_owned())]
    );
    assert!(applied.failures.is_empty() && applied.changed.is_empty());
    // Deleted outright.
    mark(&mut state, "logs", Storage::Hybrid);
    catalog.apply(&state);
    state.metadata.indices.remove("logs");
    state.metadata.version += 1;
    assert_eq!(catalog.apply(&state).removed.len(), 1);
    assert_eq!(catalog.views().len(), 0);
}

#[test]
fn a_view_that_cannot_be_built_is_named_and_the_old_one_kept() {
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    let (catalog, _) = catalog();
    catalog.apply(&state);
    edit(&mut state, "logs", |index| {
        set(index, "index.number_of_replicas", "many");
        index.settings_version += 1;
    });
    let applied = catalog.apply(&state);
    assert_eq!(applied.failures.len(), 1);
    let message = applied.failures[0].to_string();
    assert!(
        message.contains("[logs]") && message.contains("index.number_of_replicas"),
        "{message}"
    );
    assert_eq!(catalog.views().get("logs").unwrap().replicas, 1);
}

/// The request-cost rule (ADR 0218, "Cost"): over 1,000 publications that
/// each name a new record on one of 50 serverless indices, the bucket is
/// read once an index first seen and once a new record; publications that
/// change only a mapping, only replicas (auto-expand moves the settings
/// version), only a stock index, or no metadata read nothing; a record
/// that cannot be read is read once, not once a publication.
#[test]
fn publications_read_the_bucket_only_for_a_record_new_to_its_index() {
    const INDICES: usize = 50;
    const PUBLICATIONS: usize = 1_000;
    let store = Arc::new(Emulator::new(1 << 24, 7));
    let records = Arc::new(BucketRecords::new(
        Arc::clone(&store) as Arc<dyn BlobStore>,
        "c1/",
    ));
    let catalog = Catalog::new(Arc::clone(&records) as Arc<dyn RecordStore>);
    let record = |mode: &str| {
        ServerlessSettings::new(vec![(
            "index.serverless.storage.mode".to_owned(),
            mode.to_owned(),
        )])
        .unwrap()
    };
    let mut state = logs_state();
    let logs = IndexMetadata::clone(state.metadata.indices.get("logs").unwrap());
    for i in 0..INDICES {
        let mut index = logs.clone();
        index.name = format!("h{i}");
        set(&mut index, "index.uuid", &format!("uuid{i}"));
        set(&mut index, Storage::Hybrid.marker(), "true");
        set(&mut index, super::marker::RECORD_KEY, &format!("r{i}-0"));
        catalog
            .write_record(&format!("r{i}-0"), &record("hybrid"))
            .unwrap();
        state.metadata.indices.insert(index.name.clone(), index);
    }
    state.metadata.version += 1;
    let gets = || store.meter().count(S3Op::Get);
    assert_eq!(catalog.apply(&state).changed.len(), INDICES);
    assert_eq!(gets(), INDICES as u64, "one read an index first seen");
    assert!(
        catalog
            .views()
            .iter()
            .all(|v| matches!(v.record, Record::Found(_)))
    );

    for p in 0..PUBLICATIONS {
        let id = format!("r{}-{}", p % INDICES, p + 1);
        catalog.write_record(&id, &record("hybrid")).unwrap();
        name_record(&mut state, &format!("h{}", p % INDICES), &id);
        assert_eq!(catalog.apply(&state).changed.len(), 1);
    }
    assert_eq!(
        gets(),
        (INDICES + PUBLICATIONS) as u64,
        "one read a new record"
    );

    let total = store.meter().total();
    for p in 0..PUBLICATIONS {
        match p % 4 {
            0 => edit(&mut state, &format!("h{}", p % INDICES), |index| {
                index.mapping_version += 1
            }),
            1 => edit(&mut state, &format!("h{}", p % INDICES), |index| {
                set(index, "index.number_of_replicas", &format!("{}", p % 3));
                index.settings_version += 1;
            }),
            2 => edit(&mut state, "logs", |index| index.settings_version += 1),
            _ => state.version += 1,
        }
        catalog.apply(&state);
    }
    assert_eq!(
        store.meter().total(),
        total,
        "no read for a mapping, replicas, a stock index or no change"
    );

    // A record that is not in the bucket fails once and is not read again
    // a publication.
    name_record(&mut state, "h0", "never-written");
    catalog.apply(&state);
    for _ in 0..10 {
        edit(&mut state, "h0", |index| index.mapping_version += 1);
        catalog.apply(&state);
    }
    assert_eq!(store.meter().total(), total + 1);
    assert!(
        matches!(&catalog.views().get("h0").unwrap().record, Record::Failed { id, .. } if id == "never-written")
    );
}
