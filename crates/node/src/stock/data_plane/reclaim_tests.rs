//! A member's reclaim over the in-process store: who files, when it falls
//! due, what the purge removes and keeps, and that a cluster with no
//! deletes makes no reclaim request.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_cluster::LeaseClock;
use oss_cluster::heads::HeadRegisters;
use oss_format::ShardRef;
use oss_stock_cluster_state::{ClusterState, SettingValue};

use super::super::super::catalog::marker::{RECORD_KEY, Storage};
use super::super::reclaim_intent::{Intent, PREFIX, record_key};
use super::super::support::{INDEX, test_state, without_logs};
use super::{Reclaim, Stores, delay_millis, designated};

const BASE: &str = "c/";
const TTL: i64 = 60_000;

struct Clock(AtomicI64);

impl LeaseClock for Clock {
    fn now_millis(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn pause(&self, _: Duration) {}
}

/// The recorded state with `logs` marked hybrid, naming settings record
/// `rec1`, and `rust-1` and `rust-2` listed as members.
fn hybrid() -> ClusterState {
    let mut state = test_state(20, "rust-1", &[]);
    let mut node = state.nodes.nodes.get("rust-1").unwrap().clone();
    node.attributes
        .push(("oss_storage_hybrid".to_owned(), "true".to_owned()));
    state.nodes.nodes.insert("rust-1".to_owned(), node.clone());
    node.id = "rust-2".to_owned();
    state.nodes.nodes.insert("rust-2".to_owned(), node);
    let mut index = state.metadata.indices.remove(INDEX).unwrap();
    for (key, value) in [(Storage::Hybrid.marker(), "true"), (RECORD_KEY, "rec1")] {
        index
            .settings
            .0
            .insert(key.to_owned(), SettingValue::String(value.into()));
    }
    state.metadata.indices.insert(INDEX.to_owned(), index);
    state
}

fn uuid(state: &ClusterState) -> String {
    let index = state.metadata.indices.get(INDEX).unwrap();
    index.settings.get("index.uuid").unwrap().to_owned()
}

fn put(store: &Emulator, key: &str) {
    store
        .put(key, &mut SliceSource::new(b"x"), &mut [0u8; 16])
        .unwrap();
}

fn exists(store: &Emulator, key: &str) -> bool {
    store.head(key).unwrap().is_some()
}

fn reclaim(
    store: &Arc<Emulator>,
    local: &str,
    clock: &Arc<Clock>,
    applied: ClusterState,
) -> Arc<Reclaim> {
    let blob: Arc<dyn BlobStore> = store.clone();
    let stores = Stores {
        store: Arc::clone(&blob),
        shard_registers: None,
        heads: HeadRegisters::new(blob, BASE).unwrap(),
        base: BASE.to_owned(),
    };
    let applied = Arc::new(applied);
    let clock: Arc<dyn LeaseClock> = clock.clone();
    Arc::new(Reclaim::new(
        local,
        stores,
        (clock, TTL),
        Arc::new(move || Some(Arc::clone(&applied))),
    ))
}

/// Runs a tidy and waits for any drain it started.
fn tidy(reclaim: &Arc<Reclaim>) {
    reclaim.tidy();
    for _ in 0..500 {
        if !reclaim.draining.load(Ordering::Acquire) {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the drain did not finish");
}

#[test]
fn the_lowest_member_id_files_and_the_delay_follows_the_cluster_settings() {
    let mut state = hybrid();
    assert!(designated(&state, "rust-1"));
    assert!(!designated(&state, "rust-2"));
    assert_eq!(delay_millis(&state, TTL), 90_000 + 30_000 + TTL + 60_000);
    state.metadata.persistent_settings.0.insert(
        "cluster.publish.timeout".to_owned(),
        SettingValue::String("10s".into()),
    );
    state.metadata.transient_settings.0.insert(
        "cluster.follower_lag.timeout".to_owned(),
        SettingValue::String("1m".into()),
    );
    assert_eq!(delay_millis(&state, TTL), 60_000 + 10_000 + TTL + 60_000);
}

#[test]
fn an_intent_reads_back_and_a_corrupt_one_names_no_key_outside_its_place() {
    let intent = Intent {
        due: 1234,
        uuid: "u1".to_owned(),
        name: "logs".to_owned(),
        shards: 3,
        records: vec!["rec1".to_owned()],
    };
    let key = intent.key(BASE).unwrap();
    assert_eq!(key, format!("{BASE}{PREFIX}0000000001234/u1"));
    assert_eq!(Intent::parse(BASE, &key, &intent.body()), Some(intent));
    let bad = Intent::parse(BASE, &key, "logs\n3\n../other\nok_1\n").unwrap();
    assert_eq!(bad.records, vec!["ok_1".to_owned()], "a path is no record");
    assert!(Intent::parse(BASE, &key, "logs\nmany\n").is_none());
    assert!(Intent::parse(BASE, "c/stock-reclaim/12/u1", "logs\n1\n").is_none());
}

#[test]
fn a_deleted_hybrid_index_is_reclaimed_once_due_and_only_by_the_designated_member() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let id = uuid(&live);
    let deleted = without_logs(live.clone(), 21, true);
    let shard = ShardRef {
        index: INDEX,
        uuid: &id,
        shard: 0,
    };
    let segment = format!("{}_0.cfs", shard.base_path(BASE).unwrap());
    put(&store, &segment);
    put(&store, &shard.manifest_key(BASE).unwrap());
    put(&store, &record_key(BASE, "rec1"));
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    // The other member sees the same delete and files nothing.
    let other = reclaim(&store, "rust-2", &clock, deleted.clone());
    other.saw(&live);
    other.saw(&deleted);
    let one = reclaim(&store, "rust-1", &clock, deleted.clone());
    one.saw(&live);
    let before = store.meter().total();
    one.saw(&deleted);
    assert_eq!(store.meter().total(), before + 1, "one conditional PUT");
    // The delete's tombstone is at 1 ms: due a delay after it.
    let due = 1 + delay_millis(&deleted, TTL);
    let intent = format!("{BASE}{PREFIX}{due:013}/{id}");
    assert!(exists(&store, &intent));
    // Before it is due: one look when the member takes over, then nothing.
    tidy(&one);
    let lists = store.meter().count(S3Op::List);
    let total = store.meter().total();
    tidy(&one);
    assert_eq!(store.meter().total(), total, "nothing due: no request");
    assert!(exists(&store, &segment));
    clock.0.store(due, Ordering::SeqCst);
    tidy(&other);
    assert_eq!(store.meter().count(S3Op::List), lists, "not designated");
    tidy(&one);
    for key in [
        &segment,
        &shard.manifest_key(BASE).unwrap(),
        &record_key(BASE, "rec1"),
        &intent,
    ] {
        assert!(!exists(&store, key), "{key} reclaimed");
    }
    let total = store.meter().total();
    tidy(&one);
    assert_eq!(store.meter().total(), total, "nothing left: no request");
}

#[test]
fn an_index_merely_absent_or_a_record_still_named_is_left() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    let one = reclaim(&store, "rust-1", &clock, live.clone());
    one.saw(&live);
    let before = store.meter().total();
    one.saw(&without_logs(live.clone(), 21, false));
    assert_eq!(store.meter().total(), before, "absent, not tombstoned");
    // A delete whose record a live index (a restored copy) still names.
    let mut restored = without_logs(live.clone(), 22, true);
    let mut copy = live.metadata.indices.get(INDEX).unwrap().clone();
    copy.settings.0.insert(
        "index.uuid".to_owned(),
        SettingValue::String("another".into()),
    );
    restored
        .metadata
        .indices
        .insert("logs-restored".to_owned(), copy);
    put(&store, &record_key(BASE, "rec1"));
    let one = reclaim(&store, "rust-1", &clock, restored.clone());
    one.saw(&live);
    one.saw(&restored);
    clock.0.store(i64::MAX / 2, Ordering::SeqCst);
    tidy(&one);
    assert!(exists(&store, &record_key(BASE, "rec1")), "still named");
    let mut keys = Vec::new();
    // LIST: a test's look at the intents left, once.
    store
        .list_prefix(&format!("{BASE}{PREFIX}"), None, 10, &mut |k, _| {
            keys.push(k.to_owned());
        })
        .unwrap();
    assert!(keys.is_empty(), "the intent is done: {keys:?}");
}
