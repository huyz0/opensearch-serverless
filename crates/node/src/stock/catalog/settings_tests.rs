//! The stock catalog's settings: a create's split, the bucket records and
//! the composite settings, and the mapping's inflation.

use std::io::Write;
use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};

use super::Catalog;
use super::marker::{MarkerError, Storage, create_settings};
use super::settings::{BucketRecords, RecordStore, ServerlessSettings};
use super::tests::{Records, logs_state, mark, name_record};
use super::view::Record;

#[test]
fn a_created_index_reads_its_record_and_the_composite_settings_answer_both() {
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 7));
    let catalog = Catalog::new(Arc::new(BucketRecords::new(Arc::clone(&store), "c1/")));
    let create = create_settings(
        &[
            ("number_of_shards".to_owned(), "2".to_owned()),
            (
                "index.serverless.storage.mode".to_owned(),
                "hybrid".to_owned(),
            ),
            ("serverless.write_log".to_owned(), "node".to_owned()),
        ],
        "rec1",
    )
    .unwrap();
    // The creator writes the record, then sends the create naming it.
    catalog
        .write_record("rec1", create.record.as_ref().unwrap())
        .unwrap();
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    name_record(&mut state, "logs", "rec1");
    catalog.apply(&state);
    let view = Arc::clone(catalog.views().get("logs").unwrap());
    assert_eq!(view.record, Record::Found("rec1".to_owned()));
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
    assert_eq!(view.settings.get("index.serverless.nothing"), None);
    assert_eq!(
        view.auto_expand_replicas.as_deref(),
        view.settings.get("index.auto_expand_replicas")
    );
    let serverless: Vec<_> = view.settings.serverless().collect();
    assert_eq!(
        serverless,
        vec![
            ("index.serverless.storage.mode", "hybrid"),
            ("index.serverless.write_log", "node")
        ]
    );
    // An index naming no record shows its mode alone.
    let mut plain = logs_state();
    mark(&mut plain, "logs", Storage::Ebs);
    let other = Catalog::new(Arc::new(BucketRecords::new(Arc::clone(&store), "c1/")));
    other.apply(&plain);
    let view = Arc::clone(other.views().get("logs").unwrap());
    assert_eq!(
        view.settings.serverless().collect::<Vec<_>>(),
        vec![("index.serverless.storage.mode", "ebs")]
    );
}

#[test]
fn a_record_that_cannot_be_read_fails_the_view_until_a_refresh_reads_it() {
    let records = Arc::new(Records::default());
    let catalog = Catalog::new(Arc::clone(&records) as Arc<dyn RecordStore>);
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    name_record(&mut state, "logs", "late");
    assert!(catalog.apply(&state).failures.is_empty());
    let view = Arc::clone(catalog.views().get("logs").unwrap());
    assert!(
        matches!(&view.record, Record::Failed { id, why } if id == "late" && why.contains("not in the bucket")),
        "{:?}",
        view.record
    );
    let uuid = view.uuid.clone();
    records
        .write(
            "late",
            &ServerlessSettings::new(vec![(
                "index.serverless.write_log".to_owned(),
                "node".to_owned(),
            )])
            .unwrap(),
        )
        .unwrap();
    let view = catalog.refresh(&uuid).unwrap();
    assert_eq!(view.record, Record::Found("late".to_owned()));
    assert_eq!(
        catalog
            .views()
            .get("logs")
            .unwrap()
            .settings
            .get("index.serverless.write_log"),
        Some("node")
    );
    assert!(
        catalog
            .refresh("nobody")
            .unwrap_err()
            .to_string()
            .contains("no serverless index")
    );
}

#[test]
fn a_record_naming_another_mode_than_the_marker_fails_the_view() {
    let records = Arc::new(Records::default());
    records
        .write(
            "r1",
            &ServerlessSettings::new(vec![(
                "index.serverless.storage.mode".to_owned(),
                "ebs".to_owned(),
            )])
            .unwrap(),
        )
        .unwrap();
    let catalog = Catalog::new(records);
    let mut state = logs_state();
    mark(&mut state, "logs", Storage::Hybrid);
    name_record(&mut state, "logs", "r1");
    catalog.apply(&state);
    let view = Arc::clone(catalog.views().get("logs").unwrap());
    assert!(
        matches!(&view.record, Record::Failed { why, .. } if why.contains("marker [hybrid]")),
        "{:?}",
        view.record
    );
    assert_eq!(
        view.settings.get("index.serverless.storage.mode"),
        Some("hybrid")
    );
}

#[test]
fn a_create_splits_its_settings_for_the_manager_and_the_bucket() {
    let pairs = |p: &[(&str, &str)]| -> Vec<(String, String)> {
        p.iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    let split = create_settings(
        &pairs(&[
            ("index.number_of_shards", "3"),
            ("serverless.storage.mode", "ebs"),
            ("index.serverless.copies", "2"),
        ]),
        "id1",
    )
    .unwrap();
    assert_eq!(split.storage, Some(Storage::Ebs));
    assert_eq!(
        split.stock,
        pairs(&[
            ("index.number_of_shards", "3"),
            ("index.routing.allocation.require.oss_storage_ebs", "true"),
            (
                "index.routing.allocation.exclude.oss_settings_record",
                "id1"
            )
        ])
    );
    assert_eq!(
        split.record.unwrap().iter().collect::<Vec<_>>(),
        vec![
            ("index.serverless.copies", "2"),
            ("index.serverless.storage.mode", "ebs")
        ]
    );
    assert!(matches!(
        create_settings(&pairs(&[("serverless.storage.mode", "ebs"), ("index.serverless.storage.mode", "ebs")]), "i"),
        Err(MarkerError::Record(why)) if why.contains("twice")
    ));
    let big = "x".repeat(super::settings::MAX_RECORD_BYTES);
    assert!(matches!(
        create_settings(&pairs(&[("serverless.storage.mode", "ebs"), ("index.serverless.big", &big)]), "i"),
        Err(MarkerError::Record(why)) if why.contains("more than a record")
    ));
    assert_eq!(
        create_settings(
            &pairs(&[
                ("serverless.storage.mode", "ebs"),
                (super::marker::RECORD_KEY, "mine")
            ]),
            "i"
        ),
        Err(MarkerError::MarkerInCreate(
            super::marker::RECORD_KEY.to_owned()
        ))
    );
    assert_eq!(
        create_settings(&pairs(&[(super::marker::RELEASE_MARK, "u:r")]), "i"),
        Err(MarkerError::MarkerInCreate(
            super::marker::RELEASE_MARK.to_owned()
        )),
        "only a release marks an index"
    );
    let stock = create_settings(&pairs(&[("index.number_of_shards", "3")]), "i").unwrap();
    assert_eq!(stock.storage, None);
    assert_eq!(stock.stock, pairs(&[("index.number_of_shards", "3")]));
    assert_eq!(
        create_settings(&pairs(&[("index.serverless.storage.mode", "cold")]), "i"),
        Err(MarkerError::UnknownMode("cold".to_owned()))
    );
    assert_eq!(
        create_settings(&pairs(&[("index.serverless.copies", "2")]), "i"),
        Err(MarkerError::NoMode("index.serverless.copies".to_owned()))
    );
    assert_eq!(
        create_settings(&pairs(&[(Storage::Hybrid.marker(), "true")]), "i"),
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
