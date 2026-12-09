//! A seeded access-log corpus published as one `wildcard` or `keyword` shard, for
//! the cost tests of docs/specs/wildcard-field.

#![allow(dead_code)]

use std::sync::Arc;

use lucene_store::ByteBuffersDirectory;
use oss_blob::BlobStore;
use oss_format::ShardRef;
use oss_writer::index::knn::open_writer;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};
use oss_writer::publish::ShardPublisher;

/// Lines in a published shard.
pub const LINES: u32 = 20_000;
/// The node that publishes.
pub const NODE: &str = "node-1";

/// A seeded access-log line: a method, a path of a few segments and a status.
pub fn line(i: u32) -> String {
    let mut x = u64::from(i).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0xD1B5_4A32_D192_ED03;
    let mut next = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    let methods = ["GET", "POST", "PUT", "DELETE"];
    let areas = ["api", "static", "admin", "checkout", "search"];
    format!(
        "{} /{}/{}/{} {}",
        methods[next(4) as usize],
        areas[next(5) as usize],
        next(5_000),
        next(900),
        [200, 201, 301, 404, 500][next(5) as usize]
    )
}

/// `LINES` lines of `field_type`, published to `store`; the bytes the shard's blobs hold.
pub fn publish(store: &Arc<dyn BlobStore>, field_type: &str, index: &str) -> u64 {
    let mapping_text = format!(r#"{{"properties":{{"line":{{"type":"{field_type}"}}}}}}"#);
    let mapping = Mapping::parse_with(
        mapping_text.as_bytes(),
        ParseOptions {
            wildcard: true,
            ..ParseOptions::default()
        },
    )
    .expect("mapping");
    let descriptor = format!(
        r#"{{"name":"{index}","uuid":"{index}-uuid","number_of_shards":1,"mapping":{},"settings":{{}}}}"#,
        serde_json::to_string(&mapping_text).expect("json")
    );
    store
        .create_register(&format!("indices/{index}"), descriptor.as_bytes())
        .expect("descriptor");
    let before = store.meter().bytes_written();
    let dir = ByteBuffersDirectory::new();
    let (writer, derived) = open_writer(&dir, &mapping).expect("writer");
    let mut shard = Shard::new(&dir, writer, mapping, 1, Box::new(|| 0))
        .expect("shard")
        .with_derived_source(derived);
    for i in 0..LINES {
        let body = serde_json::json!({ "line": line(i) }).to_string();
        shard
            .index(&i.to_string(), body.as_bytes(), false, &Expect::default())
            .expect("indexed");
    }
    shard.refresh().expect("refresh");
    let files = shard.committed_files().expect("files");
    let uuid = format!("{index}-uuid");
    let shard_ref = ShardRef {
        index,
        uuid: &uuid,
        shard: 0,
    };
    let dyn_store = Arc::clone(store);
    let mut publisher = ShardPublisher::new(dyn_store, "", &shard_ref).expect("publisher");
    publisher
        .publish(&dir, &files, 1, NODE, 0, 1)
        .expect("published");
    store.meter().bytes_written() - before
}
