//! The stock catalog's settings: a create's split, the bucket records and
//! the composite settings, and the mapping's inflation.

use std::io::Write;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};

use super::Catalog;
use super::marker::{MarkerError, Storage, create_settings};
use super::settings::{BucketRecords, RecordStore, ServerlessSettings};
use super::tests::{Records, edit, logs_state, mark};
use super::view::Record;

#[test]
fn the_composite_settings_read_the_bucket_record_for_serverless_keys() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 7));
    let records = Arc::new(BucketRecords::new(Arc::clone(&store), "c1/"));
    let catalog = Catalog::new(records);
    let create = create_settings(&[
        ("number_of_shards".to_owned(), "2".to_owned()),
        (
            "index.serverless.storage.mode".to_owned(),
            "hybrid".to_owned(),
        ),
        ("serverless.write_log".to_owned(), "node".to_owned()),
    ])
    .unwrap();
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    let uuid = state
        .metadata
        .indices
        .get("logs")
        .unwrap()
        .settings
        .get("index.uuid")
        .unwrap()
        .to_owned();
    catalog.apply(&state);
    assert_eq!(catalog.views().get("logs").unwrap().record, Record::Missing);
    catalog.keep_create_settings(&uuid, &create).unwrap();
    let view = Arc::clone(catalog.views().get("logs").unwrap());
    assert_eq!(view.record, Record::Found);
    assert_eq!(
        view.settings.get("index.serverless.write_log"),
        Some("node")
    );
    assert_eq!(
        view.settings.get("index.serverless.storage.mode"),
        Some("hybrid")
    );
    assert_eq!(view.settings.get("index.number_of_replicas"), Some("1"));
    assert_eq!(
        view.settings.stock().get("index.serverless.write_log"),
        None
    );
    assert_eq!(
        view.auto_expand_replicas.as_deref(),
        view.settings.get("index.auto_expand_replicas")
    );
    assert_eq!(view.settings.get("index.serverless.nothing"), None);
    let serverless: Vec<_> = view.settings.serverless().collect();
    assert_eq!(
        serverless,
        vec![
            ("index.serverless.storage.mode", "hybrid"),
            ("index.serverless.write_log", "node")
        ]
    );
    // A later state with the same settings version keeps the record without a read.
    let before = store.meter().total();
    edit(&mut state, "logs", |_| {});
    catalog.apply(&state);
    assert_eq!(store.meter().total(), before);
    assert_eq!(
        catalog
            .views()
            .get("logs")
            .unwrap()
            .settings
            .get("index.serverless.write_log"),
        Some("node")
    );
}

#[test]
fn a_record_naming_another_mode_than_the_marker_is_refused() {
    let records = Arc::new(Records::default());
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    let uuid = state
        .metadata
        .indices
        .get("logs")
        .unwrap()
        .settings
        .get("index.uuid")
        .unwrap()
        .to_owned();
    records
        .write(
            &uuid,
            &ServerlessSettings::new(vec![(
                "index.serverless.storage.mode".to_owned(),
                "ebs".to_owned(),
            )])
            .unwrap(),
        )
        .unwrap();
    let catalog = Catalog::new(records);
    let applied = catalog.apply(&state);
    assert_eq!(applied.failures.len(), 1);
    assert!(
        applied.failures[0].to_string().contains("marker [hybrid]"),
        "{}",
        applied.failures[0]
    );
    assert!(catalog.views().get("logs").is_none());
}

#[test]
fn a_create_splits_its_settings_for_the_manager_and_the_bucket() {
    let pairs = |p: &[(&str, &str)]| -> Vec<(String, String)> {
        p.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let split = create_settings(&pairs(&[
        ("index.number_of_shards", "3"),
        ("serverless.storage.mode", "ebs"),
        ("index.serverless.copies", "2"),
    ]))
    .unwrap();
    assert_eq!(split.storage, Some(Storage::Ebs));
    assert_eq!(
        split.stock,
        pairs(&[
            ("index.number_of_shards", "3"),
            ("index.routing.allocation.require.oss_storage_ebs", "true")
        ])
    );
    assert_eq!(
        split.serverless,
        pairs(&[
            ("index.serverless.storage.mode", "ebs"),
            ("index.serverless.copies", "2")
        ])
    );
    let stock = create_settings(&pairs(&[("index.number_of_shards", "3")])).unwrap();
    assert_eq!(stock.storage, None);
    assert_eq!(stock.stock, pairs(&[("index.number_of_shards", "3")]));
    assert_eq!(
        create_settings(&pairs(&[("index.serverless.storage.mode", "cold")])),
        Err(MarkerError::UnknownMode("cold".to_owned()))
    );
    assert_eq!(
        create_settings(&pairs(&[("index.serverless.copies", "2")])),
        Err(MarkerError::NoMode("index.serverless.copies".to_owned()))
    );
    assert_eq!(
        create_settings(&pairs(&[(Storage::Hybrid.marker(), "true")])),
        Err(MarkerError::MarkerInCreate(
            Storage::Hybrid.marker().to_owned()
        ))
    );
    for e in [
        MarkerError::UnknownMode("cold".to_owned()),
        MarkerError::NoMode("index.serverless.copies".to_owned()),
    ] {
        assert!(
            e.to_string().contains("index.serverless.storage.mode"),
            "{e}"
        );
    }
}

#[test]
fn bucket_records_round_trip_and_refuse_what_is_not_one() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 7));
    let records = BucketRecords::new(Arc::clone(&store), "c1/");
    assert_eq!(records.read("u1").unwrap(), None);
    let settings = ServerlessSettings::new(vec![
        ("index.serverless.b".to_owned(), "2".to_owned()),
        ("index.serverless.a".to_owned(), "1".to_owned()),
    ])
    .unwrap();
    records.write("u1", &settings).unwrap();
    assert_eq!(records.read("u1").unwrap(), Some(settings));
    assert!(
        records
            .read("../x")
            .unwrap_err()
            .contains("cannot name a record")
    );
    assert!(
        ServerlessSettings::new(vec![("index.number_of_shards".to_owned(), "1".to_owned())])
            .is_err()
    );
    assert!(
        ServerlessSettings::new(vec![
            ("index.serverless.a".to_owned(), "1".to_owned()),
            ("index.serverless.a".to_owned(), "2".to_owned())
        ])
        .unwrap_err()
        .contains("twice")
    );
    assert!(
        ServerlessSettings::from_json(br#"{"index.serverless.a":1}"#)
            .unwrap_err()
            .contains("not a string")
    );
    assert!(ServerlessSettings::from_json(b"[]").is_err());
    let mut buf = [0_u8; 64];
    let big = vec![b' '; super::settings::MAX_RECORD_BYTES + 1];
    store
        .put(
            "c1/stock-index-settings/big",
            &mut oss_blob::SliceSource::new(&big),
            &mut buf,
        )
        .unwrap();
    assert!(records.read("big").unwrap_err().contains("too large"));
}

#[test]
fn a_mapping_not_compressed_by_stock_or_too_large_is_refused() {
    assert!(super::mapping::inflate(b"{}").unwrap_err().contains("DFL"));
    let mut deflater = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    deflater
        .write_all(b"{\"_doc\":{\"properties\":{}}}")
        .unwrap();
    let mut ok = b"DFL\0".to_vec();
    ok.extend(deflater.finish().unwrap());
    assert_eq!(
        super::mapping::inflate(&ok).unwrap(),
        "{\"_doc\":{\"properties\":{}}}"
    );
    let mut deflater = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::fast());
    deflater
        .write_all(&vec![b' '; oss_reader::mapping::MAX_MAPPING_BYTES + 1])
        .unwrap();
    let mut big = b"DFL\0".to_vec();
    big.extend(deflater.finish().unwrap());
    assert!(
        super::mapping::inflate(&big)
            .unwrap_err()
            .contains("larger than")
    );
}
