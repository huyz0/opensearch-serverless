//! docs/specs/metadata-on-state/SPEC.md AC-20: a node assembled with its
//! registers held in a register store writes and reads none of them in the
//! object store: the cluster configuration, a shard's commit register, and
//! an index's descriptor and change stripe all land in the register store.

#![cfg(all(feature = "reader", feature = "writer"))]

use std::borrow::Cow;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::state::{MemState, StateStore};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{CHANGES_PREFIX, DESCRIPTORS_PREFIX, IndexRecord, ShardRef, cluster_config_key};
use oss_meta::DeleteMode;
use oss_node::meta_registers::MetaRegisters;

use crate::assemble::{call, config, start_with};

/// Every key the bucket holds.
fn bucket_keys(store: &Emulator) -> Vec<String> {
    let mut keys = Vec::new();
    // LIST: a test reading back the whole emulator once.
    store
        .list_prefix("", None, 1000, &mut |k: &str, _| keys.push(k.to_owned()))
        .expect("lists");
    keys
}

fn held(state: &dyn StateStore, key: &str) -> bool {
    state
        .read(key, &mut vec![0u8; 1 << 20])
        .expect("reads")
        .is_some()
}

#[test]
fn a_node_with_its_registers_held_elsewhere_keeps_none_in_the_bucket() {
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(64 << 20));
    let mut node = config();
    node.registers = MetaRegisters::held_in(Arc::clone(&state));
    let (r, store) = start_with(node, 256 << 20);
    let put = call(
        &r,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.bucket":"auto"}}"#),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    assert_eq!(
        call(&r, "PUT", "/docs/_doc/1", Some(r#"{"n":1}"#)).status,
        201
    );
    let started = Instant::now();
    while r.role.newest_commit("docs-uuid", 0).is_none() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "nothing published"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
    let commit = ShardRef {
        index: "docs",
        uuid: "docs-uuid",
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    let config_key = cluster_config_key("").expect("key");
    #[cfg(feature = "coordinator")]
    {
        let made = call(&r, "PUT", "/fresh", None);
        assert_eq!(made.status, 200, "{}", made.text());
        assert_eq!(call(&r, "HEAD", "/fresh", None).status, 200);
        assert!(held(
            &*state,
            &oss_format::descriptor_key("", "fresh").expect("key")
        ));
        let gone = call(&r, "DELETE", "/fresh", None);
        assert_eq!(gone.status, 200, "{}", gone.text());
        assert_eq!(call(&r, "HEAD", "/fresh", None).status, 404);
    }
    assert!(held(&*state, &config_key), "the configuration is held");
    assert!(held(&*state, &commit), "the commit register is held");
    // The routes name `docs` without a descriptor: the reader needs one.
    let mut record = IndexRecord::new("docs", "docs-uuid", 1);
    record.mapping = Some(Cow::Borrowed(r#"{"properties":{"n":{"type":"integer"}}}"#));
    MetaRegisters::held_in(Arc::clone(&state))
        .descriptors(
            Arc::clone(&store) as Arc<dyn BlobStore>,
            "",
            DeleteMode::Conditional,
        )
        .expect("catalog")
        .create(&record, 1, &mut vec![0u8; 1 << 20])
        .expect("created");
    let found = call(&r, "POST", "/docs/_search", Some("{}"));
    assert_eq!(found.status, 200, "{}", found.text());
    assert!(found.text().contains(r#""_id":"1""#), "{}", found.text());
    let registers: Vec<String> = bucket_keys(&store)
        .into_iter()
        .filter(|k| {
            k.starts_with(DESCRIPTORS_PREFIX)
                || k.starts_with(CHANGES_PREFIX)
                || *k == config_key
                || *k == commit
        })
        .collect();
    assert!(
        registers.is_empty(),
        "registers in the bucket: {registers:?}"
    );
    for (op, prefix) in [
        (S3Op::Get, DESCRIPTORS_PREFIX),
        (S3Op::Get, CHANGES_PREFIX),
        (S3Op::Get, config_key.as_str()),
        (S3Op::Get, commit.as_str()),
        (S3Op::GetRange, commit.as_str()),
        (S3Op::Head, DESCRIPTORS_PREFIX),
    ] {
        assert_eq!(store.requests_under(op, prefix), 0, "{op:?} {prefix}");
    }
}
