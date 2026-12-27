//! The stock base is checked to be a stock cluster's before a release reads
//! from it; its settings records are read as text pairs.

use oss_blob::{Emulator, SliceSource};

use oss_meta::ClusterConfig;

use super::*;

fn store() -> Arc<dyn BlobStore> {
    Arc::new(Emulator::new(1 << 24, 5))
}

fn form(store: &Arc<dyn BlobStore>, base: &str, record: &str) {
    let config = ClusterConfig::new(Arc::clone(store), base).expect("base");
    let mut buf = vec![0_u8; CONFIG_BYTES];
    let first = config.read(&mut buf).expect("read");
    config
        .set_once(crate::settings::formed::FORMED, record, first, &mut buf)
        .expect("formed");
}

fn put(store: &Arc<dyn BlobStore>, key: &str, body: &str) {
    let mut buf = vec![0_u8; 4096];
    store
        .put(key, &mut SliceSource::new(body.as_bytes()), &mut buf)
        .expect("put");
}

#[test]
fn a_stock_base_is_opened_and_its_records_read() {
    let store = store();
    form(&store, "stock/", "blob+stock");
    let source = StockSource::open(Arc::clone(&store), "own/", "stock/").expect("opened");
    put(
        &store,
        "stock/stock-index-settings/r1",
        r#"{"index.serverless.storage.mode":"hybrid","index.serverless.write_log":"s3"}"#,
    );
    assert_eq!(
        source.record(Some("r1")).expect("read"),
        [
            (
                "index.serverless.storage.mode".to_owned(),
                "hybrid".to_owned()
            ),
            ("index.serverless.write_log".to_owned(), "s3".to_owned()),
        ]
    );
    assert!(source.record(None).expect("none").is_empty());
    let missing = source.record(Some("r2")).expect_err("missing");
    assert!(missing.contains("missing"), "{missing}");
    put(
        &store,
        "stock/stock-index-settings/r3",
        r#"{"a":["x","y"]}"#,
    );
    assert!(
        source
            .record(Some("r3"))
            .expect_err("a list")
            .contains("list")
    );
    put(&store, "stock/stock-index-settings/r4", "not json");
    assert!(source.record(Some("r4")).is_err());
    assert!(
        source.record(Some("../x")).is_err(),
        "an id is one key segment"
    );
    source.copier().expect("a copier");
}

#[test]
fn a_base_that_is_no_stock_clusters_is_refused() {
    let store = store();
    let empty = StockSource::open(Arc::clone(&store), "own/", "stock/")
        .err()
        .expect("unformed");
    assert!(empty.contains("holds no stock cluster"), "{empty}");
    form(&store, "plain/", "blob");
    let plain = StockSource::open(Arc::clone(&store), "own/", "plain/")
        .err()
        .expect("serverless");
    assert!(plain.contains("[blob]"), "{plain}");
    form(&store, "stock/", "blob+stock");
    let overlap = StockSource::open(Arc::clone(&store), "stock/own/", "stock/")
        .err()
        .expect("overlap");
    assert!(overlap.contains("overlap"), "{overlap}");
}
