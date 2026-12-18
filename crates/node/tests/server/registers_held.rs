//! docs/specs/metadata-on-state/SPEC.md AC-20: a node assembled with its
//! registers held in a register store sends no request of any kind under a
//! register's key to the object store: the cluster configuration, a
//! shard's commit register, an index's descriptor, tombstone marker and
//! change stripe, shard heads and bucket manifests all stay in the register
//! store. AC-23: with only the catalog held, the catalog's registers stay
//! out of the bucket while the configuration and the commit registers are
//! read and written there.

#![cfg(all(feature = "reader", feature = "writer"))]

use std::borrow::Cow;
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::register::RegisterRead;
use oss_blob::state::{MemState, StateStore};
use oss_blob::{
    BlobResult, BlobStore, ByteRange, ChunkSink, ChunkSource, CreateOutcome, Emulator, GetOutcome,
    ListPage, Meter, ObjectMeta, SwapOutcome,
};
use oss_cluster::heads::HEADS_PREFIX;
use oss_format::{
    BUCKET_OPEN_PREFIX, BUCKETS_PREFIX, CHANGES_PREFIX, DESCRIPTORS_PREFIX, IndexRecord,
    MARKERS_PREFIX, ShardRef, cluster_config_key,
};
use oss_meta::DeleteMode;
use oss_node::assemble::{Running, assemble};
use oss_node::meta_registers::MetaRegisters;
use oss_writer::mapping::Mapping;

use crate::assemble::{budget, call, config, info, writer};

/// The object store, every key any call names recorded.
struct Spy {
    inner: Arc<Emulator>,
    keys: Mutex<Vec<String>>,
}

impl Spy {
    fn saw(&self, key: &str) {
        self.keys.lock().expect("keys").push(key.to_owned());
    }
}

impl BlobStore for Spy {
    fn meter(&self) -> &Meter {
        self.inner.meter()
    }
    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        self.saw(key);
        self.inner.get(key, range, buf, sink)
    }
    fn put(&self, key: &str, body: &mut dyn ChunkSource, buf: &mut [u8]) -> BlobResult<()> {
        self.saw(key);
        self.inner.put(key, body, buf)
    }
    fn create_if_absent(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        self.saw(key);
        self.inner.create_if_absent(key, body, buf)
    }
    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        self.saw(key);
        self.inner.head(key)
    }
    fn delete(&self, key: &str) -> BlobResult<()> {
        self.saw(key);
        self.inner.delete(key)
    }
    // LIST: a pass-through that records the prefix listed.
    fn list_prefix(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        self.saw(prefix);
        // LIST: the same pass-through.
        self.inner.list_prefix(prefix, start_after, max_keys, visit)
    }
    fn read_register(&self, key: &str, buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        self.saw(key);
        self.inner.read_register(key, buf)
    }
    fn swap_register(&self, key: &str, expected: u64, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.saw(key);
        self.inner.swap_register(key, expected, value)
    }
    fn create_register(&self, key: &str, value: &[u8]) -> BlobResult<SwapOutcome> {
        self.saw(key);
        self.inner.create_register(key, value)
    }
    fn delete_register(&self, key: &str, expected: u64) -> BlobResult<bool> {
        self.saw(key);
        self.inner.delete_register(key, expected)
    }
}

fn held(state: &dyn StateStore, key: &str) -> bool {
    state
        .read(key, &mut vec![0u8; 1 << 20])
        .expect("reads")
        .is_some()
}

fn spy() -> Arc<Spy> {
    Arc::new(Spy {
        inner: Arc::new(Emulator::new(1 << 28, 9)),
        keys: Mutex::new(Vec::new()),
    })
}

/// A node over `spy` with its registers where `registers` keeps them, one
/// shard of `docs` open.
fn start(spy: &Arc<Spy>, registers: MetaRegisters) -> Running {
    let mut node = config();
    node.registers = registers;
    let budget = budget(256 << 20, 16 << 20);
    let assembled = assemble(
        &node,
        Arc::clone(spy) as Arc<dyn BlobStore>,
        &budget,
        writer(&spy.inner),
    )
    .expect("assembles");
    let mapping = Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).expect("mapping");
    assembled
        .role
        .open_shard(&info(), 0, 3, mapping)
        .expect("opens");
    assembled
        .start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            crate::support::server_config(),
            &budget,
        )
        .expect("starts")
}

#[test]
fn a_node_with_its_registers_held_elsewhere_sends_the_bucket_none_of_them() {
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(64 << 20));
    let spy = spy();
    let r = start(&spy, MetaRegisters::held_in(Arc::clone(&state)));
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
    let docs = ShardRef {
        index: "docs",
        uuid: "docs-uuid",
        shard: 0,
    };
    let commit = docs.manifest_key("").expect("key");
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
            Arc::clone(&spy.inner) as Arc<dyn BlobStore>,
            "",
            DeleteMode::Conditional,
        )
        .expect("catalog")
        .create(&record, 1, &mut vec![0u8; 1 << 20])
        .expect("created");
    let found = call(&r, "POST", "/docs/_search", Some("{}"));
    assert_eq!(found.status, 200, "{}", found.text());
    assert!(found.text().contains(r#""_id":"1""#), "{}", found.text());
    let prefixes = [
        DESCRIPTORS_PREFIX,
        MARKERS_PREFIX,
        CHANGES_PREFIX,
        HEADS_PREFIX,
        BUCKETS_PREFIX,
        BUCKET_OPEN_PREFIX,
    ];
    let seen = spy.keys.lock().expect("keys");
    let registers: Vec<&String> = seen
        .iter()
        .filter(|k| prefixes.iter().any(|p| k.starts_with(p)) || **k == config_key || **k == commit)
        .collect();
    assert!(
        registers.is_empty(),
        "register requests to the bucket: {registers:?}"
    );
}

/// Waits for `docs` to publish on `r`.
fn published(r: &Running) {
    let started = Instant::now();
    while r.role.newest_commit("docs-uuid", 0).is_none() {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "nothing published"
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn a_node_with_only_its_catalog_held_elsewhere_keeps_config_and_commits_in_the_bucket() {
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(64 << 20));
    let spy = spy();
    let r = start(&spy, MetaRegisters::catalog_in(Arc::clone(&state)));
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
    published(&r);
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
        assert!(held(
            &*state,
            &oss_format::descriptor_key("", "fresh").expect("key")
        ));
        let gone = call(&r, "DELETE", "/fresh", None);
        assert_eq!(gone.status, 200, "{}", gone.text());
    }
    assert!(!held(&*state, &config_key), "the configuration stays out");
    assert!(!held(&*state, &commit), "the commit register stays out");
    let bucket = |key: &str| {
        spy.inner
            .read_register(key, &mut vec![0u8; 1 << 20])
            .expect("reads")
            .is_some()
    };
    assert!(bucket(&config_key) && bucket(&commit));
    // The catalog names `docs` in the register store; its commit is read
    // from the bucket.
    let mut record = IndexRecord::new("docs", "docs-uuid", 1);
    record.mapping = Some(Cow::Borrowed(r#"{"properties":{"n":{"type":"integer"}}}"#));
    MetaRegisters::catalog_in(Arc::clone(&state))
        .descriptors(
            Arc::clone(&spy.inner) as Arc<dyn BlobStore>,
            "",
            DeleteMode::Conditional,
        )
        .expect("catalog")
        .create(&record, 1, &mut vec![0u8; 1 << 20])
        .expect("created");
    let found = call(&r, "POST", "/docs/_search", Some("{}"));
    assert_eq!(found.status, 200, "{}", found.text());
    assert!(found.text().contains(r#""_id":"1""#), "{}", found.text());
    let seen = spy.keys.lock().expect("keys");
    let catalog: Vec<&String> = seen
        .iter()
        .filter(|k| {
            [DESCRIPTORS_PREFIX, MARKERS_PREFIX, CHANGES_PREFIX]
                .iter()
                .any(|p| k.starts_with(p))
        })
        .collect();
    assert!(
        catalog.is_empty(),
        "catalog requests to the bucket: {catalog:?}"
    );
}
