//! A member's reclaim over the in-process store: who files, when it falls
//! due, what the purge removes and keeps, what a drain costs, how a failed
//! one waits, and that a cluster with no deletes makes no reclaim request.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_cluster::heads::{HeadRegisters, ShardHeadStore, shard_head_key};
use oss_cluster::{LeaseClock, LeaseConfig, LivenessOracle, Membership};
use oss_format::ShardRef;
use oss_stock_cluster_state::{ClusterState, SettingValue};

use super::super::super::catalog::marker::{RECORD_KEY, Storage};
use super::super::reclaim_intent::{Intent, MAX_BODY, PREFIX};
use super::super::reclaim_when::{RETRY_MILLIS, RETRY_MOST_MILLIS};
use super::super::support::{INDEX, test_state, without_logs};
use super::missed::WATERMARK;
use super::{Drained, Next, Reclaim, Stores, delay_millis, designated, retry_millis};

pub(super) const BASE: &str = "c/";
pub(super) const TTL: i64 = 60_000;

pub(super) struct Clock(pub(super) AtomicI64);

impl LeaseClock for Clock {
    fn now_millis(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn pause(&self, _: Duration) {}
}

/// The recorded state with `logs` marked hybrid, naming settings record
/// `rec1`, and `rust-1` and `rust-2` listed as members.
pub(super) fn hybrid() -> ClusterState {
    let mut state = test_state(20, "rust-1", &[]);
    let mut node = state.nodes.nodes.get("rust-1").unwrap().clone();
    node.attributes
        .push(("oss_storage_hybrid".to_owned(), "true".to_owned()));
    state.nodes.nodes.insert("rust-1".to_owned(), node.clone());
    node.id = "rust-2".to_owned();
    state.nodes.nodes.insert("rust-2".to_owned(), node);
    let mut index = std::sync::Arc::unwrap_or_clone(state.metadata.indices.remove(INDEX).unwrap());
    for (key, value) in [(Storage::Hybrid.marker(), "true"), (RECORD_KEY, "rec1")] {
        index
            .settings
            .0
            .insert(key.to_owned(), SettingValue::String(value.into()));
    }
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), index);
    state
}

pub(super) fn uuid(state: &ClusterState) -> String {
    let index = state.metadata.indices.get(INDEX).unwrap();
    index.settings.get("index.uuid").unwrap().to_owned()
}

pub(super) fn put(store: &Emulator, key: &str) {
    store
        .put(key, &mut SliceSource::new(b"x"), &mut [0u8; 16])
        .unwrap();
}

pub(super) fn exists(store: &Emulator, key: &str) -> bool {
    store.head(key).unwrap().is_some()
}

fn record_key(id: &str) -> String {
    format!("{BASE}stock-index-settings/{id}")
}

/// Takes shard `shard`'s head of `index` naming `uuid`, as a writer does.
fn take_head(store: &Arc<Emulator>, clock: &Arc<Clock>, shard: u32, uuid: &str) {
    let blob: Arc<dyn BlobStore> = store.clone();
    let clock: Arc<dyn LeaseClock> = clock.clone();
    let config = LeaseConfig {
        ttl_millis: TTL,
        max_members: 4,
        conditional_deletes: false,
    };
    let members = Membership::new(Arc::clone(&blob), BASE, Arc::clone(&clock), config).unwrap();
    let oracle = Arc::new(LivenessOracle::new(Arc::new(members)));
    ShardHeadStore::new(blob, BASE, clock, TTL, oracle)
        .unwrap()
        .acquire(INDEX, shard, "n1", "en1", Some(uuid))
        .unwrap();
}

fn head_exists(store: &Emulator, shard: u32) -> bool {
    let mut buf = [0u8; 4096];
    store
        .read_register(&shard_head_key(BASE, INDEX, shard), &mut buf)
        .unwrap()
        .is_some()
}

fn shards(state: &ClusterState) -> u32 {
    let index = state.metadata.indices.get(INDEX).unwrap();
    index
        .settings
        .get("index.number_of_shards")
        .unwrap()
        .parse()
        .unwrap()
}

pub(super) fn intents_left(store: &Emulator) -> Vec<String> {
    let mut keys = Vec::new();
    // LIST: a test's look at the intents left, once.
    store
        .list_prefix(&format!("{BASE}{PREFIX}"), None, 10, &mut |k, _| {
            keys.push(k.to_owned());
        })
        .unwrap();
    keys
}

pub(super) fn reclaim(
    store: &Arc<Emulator>,
    local: &str,
    clock: &Arc<Clock>,
    applied: ClusterState,
) -> Arc<Reclaim> {
    reclaim_over(
        store,
        local,
        clock,
        &Arc::new(Mutex::new(Arc::new(applied))),
    )
}

/// A reclaim whose applied state is what `applied` holds at each read.
pub(super) fn reclaim_over(
    store: &Arc<Emulator>,
    local: &str,
    clock: &Arc<Clock>,
    applied: &Arc<Mutex<Arc<ClusterState>>>,
) -> Arc<Reclaim> {
    let blob: Arc<dyn BlobStore> = store.clone();
    let stores = Stores {
        store: Arc::clone(&blob),
        shard_registers: None,
        heads: HeadRegisters::new(blob, BASE).unwrap(),
        base: BASE.to_owned(),
    };
    let applied = Arc::clone(applied);
    let clock: Arc<dyn LeaseClock> = clock.clone();
    Arc::new(Reclaim::new(
        local,
        stores,
        (clock, TTL),
        Arc::new(move || Some(Arc::clone(&applied.lock().unwrap()))),
    ))
}

/// Runs a tidy and waits for any drain it started.
pub(super) fn tidy(reclaim: &Arc<Reclaim>) {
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
    for name in ["../x", "a/b", "..", "a#b"] {
        assert!(
            Intent::parse(BASE, &key, &format!("{name}\n1\n")).is_none(),
            "{name}"
        );
    }
    for shards in ["0", "1025", "4294967295"] {
        let body = format!("logs\n{shards}\n");
        assert!(
            Intent::parse(BASE, &key, &body).is_none(),
            "{shards} shards"
        );
    }
    assert!(Intent::parse(BASE, &key, "logs\n1024\n").is_some());
}

#[test]
fn a_failed_drain_waits_longer_each_time_up_to_a_ceiling() {
    assert_eq!(retry_millis(0), RETRY_MILLIS);
    assert_eq!(retry_millis(1), 2 * RETRY_MILLIS);
    assert_eq!(retry_millis(30), RETRY_MOST_MILLIS);
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let clock = Arc::new(Clock(AtomicI64::new(1_000)));
    let one = reclaim(&store, "rust-1", &clock, hybrid());
    for wait in [RETRY_MILLIS, 2 * RETRY_MILLIS, 4 * RETRY_MILLIS] {
        one.settle(0, Drained::Failed(None), true);
        assert_eq!(one.schedule.lock().unwrap().next, Next::At(1_000 + wait));
    }
    // An intent due sooner than the wait is not put off.
    one.settle(0, Drained::Failed(Some(2_000)), true);
    assert_eq!(one.schedule.lock().unwrap().next, Next::At(2_000));
    one.settle(0, Drained::Next(Next::Nothing), true);
    one.settle(0, Drained::Failed(None), true);
    assert_eq!(
        one.schedule.lock().unwrap().next,
        Next::At(1_000 + RETRY_MILLIS),
        "a clean drain starts the waits over"
    );
}

#[test]
fn a_drain_ending_keeps_what_was_filed_and_a_lost_designation_meanwhile() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let clock = Arc::new(Clock(AtomicI64::new(1_000)));
    let live = hybrid();
    let one = reclaim(&store, "rust-1", &clock, live.clone());
    // Filed while a drain ran: the drain's own answer does not hide it.
    one.schedule.lock().unwrap().next = Next::Nothing;
    one.saw(&live);
    one.saw(&without_logs(live.clone(), 21, true));
    one.settle(0, Drained::Next(Next::Nothing), true);
    let filed = 1 + delay_millis(&live, TTL);
    assert_eq!(one.schedule.lock().unwrap().next, Next::At(filed));
    // Not designated while a drain ran: it lists again once designated.
    let mut elsewhere = live.clone();
    elsewhere.nodes.nodes.remove("rust-1");
    one.saw(&elsewhere);
    one.settle(0, Drained::Next(Next::Nothing), true);
    assert_eq!(one.schedule.lock().unwrap().next, Next::Unknown);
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
    put(&store, &record_key("rec1"));
    // A later index under the same name keeps its own storage.
    let later = ShardRef {
        index: INDEX,
        uuid: "later",
        shard: 0,
    };
    let later_segment = format!("{}_0.cfs", later.base_path(BASE).unwrap());
    put(&store, &later_segment);
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    take_head(&store, &clock, 0, &id);
    take_head(&store, &clock, 1, "later");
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
    // The look walks the tombstones past the watermark: its GET, a HEAD of
    // shard 0's register (still there), a LIST for the shard count, the
    // conditional PUT finding the intent filed, and the watermark's PUT;
    // then one LIST of the intents.
    let (lists, total) = (store.meter().count(S3Op::List), store.meter().total());
    tidy(&one);
    assert_eq!(store.meter().count(S3Op::List), lists + 2, "one look");
    assert_eq!(store.meter().total(), total + 6, "the walk and the look");
    assert!(exists(&store, &format!("{BASE}{WATERMARK}")));
    let lists = store.meter().count(S3Op::List);
    let total = store.meter().total();
    tidy(&one);
    assert_eq!(store.meter().total(), total, "nothing due: no request");
    assert!(exists(&store, &segment));
    clock.0.store(due, Ordering::SeqCst);
    tidy(&other);
    assert_eq!(store.meter().count(S3Op::List), lists, "not designated");
    tidy(&one);
    // One LIST of the intents and one of each shard's prefix.
    let n = shards(&live);
    assert_eq!(
        store.meter().count(S3Op::List),
        lists + 1 + u64::from(n),
        "a drain's LISTs"
    );
    for key in [&segment, &shard.manifest_key(BASE).unwrap(), &intent] {
        assert!(!exists(&store, key), "{key} reclaimed");
    }
    assert!(!head_exists(&store, 0), "the deleted index's head");
    assert!(n < 2 || head_exists(&store, 1), "a later index's head");
    assert!(exists(&store, &later_segment), "a later index's segment");
    assert!(
        exists(&store, &record_key("rec1")),
        "a snapshot may name the record"
    );
    let total = store.meter().total();
    tidy(&one);
    assert_eq!(store.meter().total(), total, "nothing left: no request");
}

#[test]
fn an_index_merely_absent_is_left_and_an_intent_naming_a_live_index_is_dropped() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let id = uuid(&live);
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    let one = reclaim(&store, "rust-1", &clock, live.clone());
    one.saw(&live);
    let before = store.meter().total();
    one.saw(&without_logs(live.clone(), 21, false));
    assert_eq!(store.meter().total(), before, "absent, not tombstoned");
    // An intent whose index the applied state holds again (restored under
    // its uuid) is dropped, and nothing of the index goes.
    let shard = ShardRef {
        index: INDEX,
        uuid: &id,
        shard: 0,
    };
    let segment = format!("{}_0.cfs", shard.base_path(BASE).unwrap());
    put(&store, &segment);
    let intent = format!("{BASE}{PREFIX}{:013}/{id}", 10);
    store
        .put(&intent, &mut SliceSource::new(b"logs\n1\n"), &mut [0u8; 16])
        .unwrap();
    let too_big = format!("{BASE}{PREFIX}{:013}/big", 11);
    let body = vec![b'a'; MAX_BODY + 1];
    store
        .put(&too_big, &mut SliceSource::new(&body), &mut [0u8; 16])
        .unwrap();
    tidy(&one);
    assert!(exists(&store, &segment), "a live index's storage");
    assert_eq!(
        intents_left(&store),
        vec![too_big],
        "the oversized one is left"
    );
    assert_eq!(
        one.schedule.lock().unwrap().next,
        Next::Nothing,
        "an unreadable intent is no failure to retry"
    );
}

#[test]
fn a_member_s_reclaim_leaves_every_call_to_the_engine_it_wraps() {
    use super::super::echo::{ALL, Echo, assert_forwards, state_and_copy};
    use super::super::reclaim_engine::Reclaiming;
    let store = Arc::new(Emulator::new(1 << 20, 3));
    let clock = Arc::new(Clock(AtomicI64::new(1_000)));
    let (state, assigned) = state_and_copy();
    let echo = Arc::new(Echo::default());
    let engine = Reclaiming::new(
        Arc::clone(&echo) as Arc<dyn super::super::engine::Engine>,
        reclaim(&store, "member-1", &clock, state.clone()),
    );
    assert_forwards(&engine, &echo, (&state, &assigned), &ALL);
}
