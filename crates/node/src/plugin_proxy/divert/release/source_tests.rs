//! The stock base is checked to be a stock cluster's before a release reads
//! from it; its settings records are read as text pairs.

use oss_blob::{Emulator, S3Op, SliceSource};

use oss_meta::ClusterConfig;

use super::*;

fn emulator() -> Arc<Emulator> {
    Arc::new(Emulator::new(1 << 24, 5))
}

fn store() -> Arc<dyn BlobStore> {
    emulator()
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
            .contains("not a string")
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

#[test]
fn an_open_and_a_record_cost_one_get_each_and_a_bad_base_or_register_is_refused() {
    let emulator = emulator();
    let store: Arc<dyn BlobStore> = Arc::clone(&emulator) as Arc<dyn BlobStore>;
    form(&store, "stock/", "blob+stock");
    put(
        &store,
        "stock/stock-index-settings/r1",
        r#"{"index.serverless.write_log":"s3"}"#,
    );
    let before = emulator.requests_under(S3Op::Get, "stock/");
    let source = StockSource::open(Arc::clone(&store), "own/", "stock/").expect("opened");
    assert_eq!(
        emulator.requests_under(S3Op::Get, "stock/") - before,
        1,
        "one register read"
    );
    source.record(Some("r1")).expect("read");
    assert_eq!(
        emulator.requests_under(S3Op::Get, "stock/") - before,
        2,
        "one record read"
    );
    let slashless = StockSource::open(Arc::clone(&store), "own/", "stock")
        .err()
        .expect("no slash");
    assert!(!slashless.is_empty());
    let key = oss_format::cluster_config_key("broken/").expect("key");
    put(&store, &key, "not a register");
    let broken = StockSource::open(Arc::clone(&store), "own/", "broken/")
        .err()
        .expect("corrupt");
    assert!(broken.contains("[broken/]"), "{broken}");
    put(
        &store,
        "stock/stock-index-settings/r2",
        r#"{"index.serverless.a":1,"index.serverless.b":{"c":"d"}}"#,
    );
    let typed = source.record(Some("r2")).expect_err("not text values");
    assert!(typed.contains("not a string"), "{typed}");
}
