//! docs/specs/node-refresh-wait: a refresh waits for the search nodes
//! instead of publishing a commit, under the `serving` and `everywhere`
//! visibilities.

#![cfg(feature = "writer")]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::{NodeLogEpoch, ShardKey, WalRecord};
use oss_node::writer::{Publishing, RefreshVisibility, RoleTarget, Routes, TailSink, WriterRole};
use oss_writer::bulk::{
    Bulk, BulkBudget, Defaults, IdGenerator, IndexInfo, ItemResult, Owner, Planned, StreamConfig,
    stream,
};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};
use oss_writer::mapping::Mapping;
use oss_writer::publish::lazy::Policy;

#[cfg(feature = "reader")]
#[path = "../support/mod.rs"]
mod support;

struct Lease;

impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}

struct Admit;

impl ShardAdmission for Admit {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

struct Local;

impl Routes for Local {
    fn index(&self, _: &str) -> Option<IndexInfo> {
        Some(info())
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn forward(&self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        Vec::new()
    }
}

fn info() -> IndexInfo {
    IndexInfo {
        name: "logs".into(),
        uuid: "logs-uuid".into(),
        shards: 1,
        layout: None,
        partition_size: 1,
        routing_shards: 1,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::HYBRID,
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

/// A sink that answers every wait with `confirms` and records what it was
/// asked.
struct Sink {
    confirms: bool,
    asked: Mutex<Vec<(String, u32, bool)>>,
}

impl Sink {
    fn new(confirms: bool) -> Arc<Self> {
        Arc::new(Self {
            confirms,
            asked: Mutex::new(Vec::new()),
        })
    }
}

impl TailSink for Sink {
    fn acked(&self, _: &str, _: &str, _: u32, _: &[WalRecord<'static>]) {}

    fn published(&self, _: &str, _: u32, _: i64) {}

    fn released(&self, _: &str, _: u32) {}

    fn await_visible(&self, uuid: &str, shard: u32, grants: bool) -> bool {
        self.asked
            .lock()
            .expect("lock")
            .push((uuid.to_owned(), shard, grants));
        self.confirms
    }
}

struct Rig {
    store: Arc<Emulator>,
    role: WriterRole,
}

/// A role under `visibility` with `sink` installed.
fn rig(visibility: RefreshVisibility, sink: Option<Arc<Sink>>) -> Rig {
    rig_mapping(
        visibility,
        sink,
        Mapping::parse(br#"{"properties":{"n":{"type":"integer"}}}"#).unwrap(),
    )
}

fn rig_mapping(visibility: RefreshVisibility, sink: Option<Arc<Sink>>, mapping: Mapping) -> Rig {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let log =
        NodeLogStore::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", "node-1").expect("names");
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        7,
        Box::new(Lease),
        Box::new(Admit),
        CommitterConfig {
            window: Duration::from_millis(0),
            ..CommitterConfig::default()
        },
    ));
    let ticking = Arc::new(AtomicU64::new(0));
    let publishing = Publishing::new(
        oss_node::meta_registers::MetaRegisters::default(),
        Arc::clone(&store) as Arc<dyn BlobStore>,
        "",
        "node-1",
        Policy::new(1_000_000, 0, 250),
        Box::new(move || ticking.load(Ordering::SeqCst)),
    );
    let role = WriterRole::new(committer, Arc::new(Local)).with_publishing(publishing);
    if let Some(sink) = sink {
        assert!(role.set_tail_sink(sink));
    }
    role.set_refresh_visibility(visibility);
    open(&role, mapping);
    Rig { store, role }
}

fn open(role: &WriterRole, mapping: Mapping) {
    role.open_shard(&info(), 0, 3, mapping).expect("opens");
}

fn write(role: &WriterRole) {
    write_doc(role, r#"{"n":1}"#);
}

fn write_doc(role: &WriterRole, source: &str) {
    let defaults = Defaults {
        index: Some("logs".into()),
        ..Defaults::default()
    };
    let budget = BulkBudget::new(1 << 20, 2);
    let config = StreamConfig {
        slice_bytes: 1 << 20,
        max_wait: Duration::from_secs(5),
    };
    let mut target = RoleTarget::new(role);
    let mut ids = IdGenerator::new(0, [0; 6]);
    let mut buffer = [0u8; 4096];
    let mut run = Bulk::new(&mut target, &mut ids, 1, false);
    // ALLOC: a fixed fixture bulk body under256 bytes.
    let text = format!("{{\"index\":{{\"_id\":\"a\"}}}}\n{source}\n");
    let mut body = text.as_bytes();
    stream(&mut body, &mut buffer, &defaults, &budget, config, &mut run).expect("streams");
    run.finish().expect("finishes");
}

fn puts(r: &Rig) -> u64 {
    r.store.meter().count(S3Op::Put)
}

fn found(r: &Rig) -> bool {
    r.role.get(&info(), 0, "a", false).expect("gets").is_some()
}

#[test]
fn a_confirmed_wait_makes_the_refresh_publish_nothing() {
    let sink = Sink::new(true);
    let r = rig(RefreshVisibility::Serving, Some(Arc::clone(&sink)));
    write(&r.role);
    let before = S3Op::ALL.map(|op| r.store.meter().count(op));
    r.role.refresh(&info(), 0).expect("refreshes");
    assert_eq!(
        S3Op::ALL.map(|op| r.store.meter().count(op)),
        before,
        "scalar confirmed refresh does no store work"
    );
    assert!(r.role.newest_commit("logs-uuid", 0).is_none());
    assert!(found(&r), "the engine refreshed");
    assert_eq!(
        *sink.asked.lock().expect("lock"),
        [("logs-uuid".to_owned(), 0, false)]
    );
}

#[test]
fn everywhere_asks_the_wait_to_cover_grants() {
    let sink = Sink::new(true);
    let r = rig(RefreshVisibility::Everywhere, Some(Arc::clone(&sink)));
    write(&r.role);
    r.role.refresh(&info(), 0).expect("refreshes");
    assert_eq!(
        *sink.asked.lock().expect("lock"),
        [("logs-uuid".to_owned(), 0, true)]
    );
}

#[test]
fn a_wait_that_does_not_confirm_falls_back_to_publishing() {
    let sink = Sink::new(false);
    let r = rig(RefreshVisibility::Serving, Some(Arc::clone(&sink)));
    write(&r.role);
    let before = puts(&r);
    r.role.refresh(&info(), 0).expect("refreshes");
    assert_eq!(puts(&r) - before, 2, "a blob and a swap");
    assert!(r.role.newest_commit("logs-uuid", 0).is_some());
    assert!(found(&r));
    assert_eq!(sink.asked.lock().expect("lock").len(), 1);
}

#[test]
fn the_owner_visibility_never_waits_and_publishes() {
    let sink = Sink::new(true);
    let r = rig(RefreshVisibility::Owner, Some(Arc::clone(&sink)));
    write(&r.role);
    r.role.refresh(&info(), 0).expect("refreshes");
    assert!(sink.asked.lock().expect("lock").is_empty());
    assert!(r.role.newest_commit("logs-uuid", 0).is_some());
}

#[test]
fn with_no_sink_a_waiting_visibility_publishes() {
    let r = rig(RefreshVisibility::Serving, None);
    write(&r.role);
    r.role.refresh(&info(), 0).expect("refreshes");
    assert!(r.role.newest_commit("logs-uuid", 0).is_some());
}

#[test]
fn a_refresh_does_not_wait_for_the_upload_of_a_publish_in_progress() {
    use oss_blob::emulator::hold::Release;
    let sink = Sink::new(true);
    let r = rig(RefreshVisibility::Serving, Some(Arc::clone(&sink)));
    write(&r.role);
    // The publish's first upload is held at the store until released, so
    // the publish cannot finish while the refresh runs. Nothing else in this
    // rig writes between here and the publish (no timer runs), so the held
    // PUT is the publish's.
    let upload = r.store.hold_next(S3Op::Put, 1).remove(0);
    std::thread::scope(|scope| {
        let publishing = scope.spawn(|| r.role.publish_due().published);
        assert!(
            upload.wait_arrived(Duration::from_secs(30)),
            "the pass has the commit and is in its first upload"
        );
        write(&r.role);
        let (done, refreshed) = std::sync::mpsc::sync_channel(1);
        let role = &r.role;
        scope.spawn(move || {
            role.refresh(&info(), 0).expect("refreshes");
            done.send(()).expect("sends");
        });
        // A refresh that waited for the upload would still be waiting. The
        // wait is under the emulator's 60 s hold limit; on a timeout the
        // upload is let go first, so the publish thread ends at once.
        if refreshed.recv_timeout(Duration::from_secs(30)).is_err() {
            upload.release(Release::Fail);
            panic!("the refresh did not return while the upload was held");
        }
        assert!(!publishing.is_finished(), "still uploading");
        upload.release(Release::Land);
        assert_eq!(publishing.join().expect("joins"), 1);
    });
    assert!(r.role.newest_commit("logs-uuid", 0).is_some());
}

// docs/specs/vector-refresh-publication AC-2 and AC-3
#[test]
fn vector_mappings_require_publication_even_when_the_tail_confirms_visibility() {
    for properties in [
        r#"{"v":{"type":"knn_vector","dimension":3}}"#,
        r#"{"children":{"type":"nested","properties":{"v":{"type":"knn_vector","dimension":3}}}}"#,
        r#"{"v":{"type":"knn_vector","model_id":"unloaded"}}"#,
        r#"{"text":{"type":"text","fields":{"v":{"type":"knn_vector","dimension":3}}}}"#,
    ] {
        let text = format!(r#"{{"properties":{properties}}}"#);
        let mapping = Mapping::from_descriptor(Some(&text)).unwrap();
        let sink = Sink::new(true);
        let r = rig_mapping(
            RefreshVisibility::Everywhere,
            Some(Arc::clone(&sink)),
            mapping,
        );
        let root_vector = properties.starts_with("{\"v\":{\"type\":\"knn_vector\",\"dimension\"");
        if root_vector {
            write_doc(&r.role, r#"{"n":1,"v":[0,0,0]}"#);
        } else {
            write(&r.role);
        }
        let before = S3Op::ALL.map(|op| r.store.meter().count(op));
        r.role.refresh(&info(), 0).unwrap();
        let delta = S3Op::ALL.map(|op| r.store.meter().count(op));
        let delta = std::array::from_fn::<_, 7, _>(|i| delta[i].saturating_sub(before[i]));
        println!("VECTOR_REFRESH_OPERATIONS {delta:?}");
        for (op, actual) in S3Op::ALL.into_iter().zip(delta) {
            assert_eq!(
                actual,
                match op {
                    S3Op::Get => 1,
                    S3Op::Put => 2,
                    _ => 0,
                },
                "{op:?}"
            );
        }
        assert_eq!(
            *sink.asked.lock().unwrap(),
            [("logs-uuid".to_owned(), 0, true)],
            "keep existing grant revocation/wait semantics"
        );
        assert!(r.role.newest_commit("logs-uuid", 0).is_some());
        assert!(found(&r));
        let settled = S3Op::ALL.map(|op| r.store.meter().count(op));
        r.role.refresh(&info(), 0).unwrap();
        assert_eq!(
            S3Op::ALL.map(|op| r.store.meter().count(op)),
            settled,
            "an unchanged refresh adds no store work"
        );
        #[cfg(feature = "reader")]
        if root_vector {
            warm_search(&r, &text);
        }
    }
}

#[cfg(feature = "reader")]
fn warm_search(r: &Rig, mapping: &str) {
    let mut record = oss_format::IndexRecord::new("logs", "logs-uuid", 1);
    record.mapping = Some(std::borrow::Cow::Borrowed(mapping));
    let descriptors = oss_meta::DescriptorStore::new(
        Arc::clone(&r.store) as Arc<dyn BlobStore>,
        "",
        oss_meta::DeleteMode::Conditional,
    )
    .unwrap();
    // ALLOC: fixed64KiB fixture descriptor buffer.
    descriptors
        .create(&record, 1, &mut vec![0; 1 << 16])
        .unwrap();
    let budget = oss_mem::MemoryBudget::new(
        &support::budget_config()
            .with_pool(oss_mem::Pool::Transport, 8 << 20)
            .unwrap(),
    );
    let buffers =
        oss_mem::BufferPool::new(&budget, oss_mem::Pool::Transport, oss_mem::SMALL_BUFFER, 8)
            .unwrap();
    let store = Arc::new(oss_blob::PooledStore::new(
        oss_blob::Shared::new(Arc::clone(&r.store) as Arc<dyn BlobStore>),
        buffers,
    ));
    let (server, _) = oss_node::search::start_reader(
        std::net::TcpListener::bind("127.0.0.1:0").unwrap(),
        support::server_config(),
        store,
        "",
        "reader",
        &budget,
    )
    .unwrap();
    for body in [
        br#"{"query":{"match_all":{}}}"#.as_slice(),
        br#"{"query":{"knn":{"v":{"vector":[0,0,0],"k":1}}}}"#.as_slice(),
    ] {
        let search = || support::request(server.local_addr(), "POST", "/logs/_search", Some(body));
        let first = search();
        assert_eq!(first.status, 200, "{}", first.text());
        let first: serde_json::Value = serde_json::from_str(&first.text()).unwrap();
        assert_eq!(first["hits"]["total"]["value"], 1);
        assert_eq!(first["hits"]["hits"][0]["_score"], 1.0);
        let counts = S3Op::ALL.map(|op| r.store.meter().count(op));
        let bytes = r.store.meter().bytes_read();
        let again = search();
        assert_eq!(again.status, 200, "{}", again.text());
        assert_eq!(S3Op::ALL.map(|op| r.store.meter().count(op)), counts);
        assert_eq!(r.store.meter().bytes_read(), bytes);
    }
}
