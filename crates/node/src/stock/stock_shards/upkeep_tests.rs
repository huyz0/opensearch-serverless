//! The upkeep of the stock copies held here: flushes on translog size and
//! on idle, rolls, background refreshes of searched copies, and a
//! primary's global checkpoint sync to its copies.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_stock_cluster_state::ClusterState;
use oss_stock_cluster_state::wire::settings::SettingValue;
use oss_stock_wire::replication::actions::{
    GLOBAL_CHECKPOINT_SYNC_REPLICA, RETENTION_LEASE_BACKGROUND_SYNC_REPLICA,
};
use oss_stock_wire::replication::{GlobalCheckpointSyncRequest, read_concrete};
use oss_stock_wire::shard::ShardId;
use oss_testkit::TempDir;
use oss_transport::stream::Input;

use super::super::data_plane::{Engine, INDEX};
use super::StockShards;
use super::primary_writes_tests::{bulk as shard_bulk, leader, replica, with_replica};
use super::recovery_support::shard;
use super::replica_support::{Network, Replica};
use super::shards::lock;
use super::tests::{assigned, bulk, index, shards, state};
use super::upkeep::{Knobs, Owed, SHARD_INACTIVE, Tended, knobs, start};

pub(super) fn open_primary(root: &TempDir) -> (StockShards, oss_stock_wire::shard::ShardId) {
    let stock = shards(root);
    let copy = assigned(true, "new shard recovery", "a0");
    stock.open(&state(), &copy).unwrap();
    (stock, copy.shard)
}

fn tend(
    stock: &StockShards,
    shard: &oss_stock_wire::shard::ShardId,
    knobs: Knobs,
    now: Instant,
) -> Tended {
    let slot = stock.slot(shard).unwrap();
    stock.tend((shard, &slot), knobs, now)
}

fn uncommitted(stock: &StockShards, shard: &oss_stock_wire::shard::ShardId) -> bool {
    let slot = stock.slot(shard).unwrap();
    lock(&slot)
        .with(|s| s.has_uncommitted_operations())
        .unwrap()
}

pub(super) fn with_settings(pairs: &[(&str, &str)]) -> ClusterState {
    let mut state = state();
    let mut metadata = Arc::unwrap_or_clone(state.metadata.indices.get(INDEX).unwrap().clone());
    for (key, value) in pairs {
        metadata
            .settings
            .0
            .insert((*key).to_owned(), SettingValue::String((*value).to_owned()));
    }
    state
        .metadata
        .indices
        .insert_shared(INDEX.to_owned(), metadata);
    state
}

#[test]
fn an_index_s_settings_are_read_and_defaults_fill_the_rest() {
    let copy = assigned(true, "new shard recovery", "a0");
    let defaults = Knobs::default();
    assert_eq!(knobs(None, &copy.shard), defaults);
    assert_eq!(defaults.flush_threshold, 512 << 20);
    assert_eq!(defaults.generation_threshold, 64 << 20);
    assert_eq!(defaults.sync_every, Duration::from_secs(30));
    assert_eq!(defaults.search_idle, Duration::from_secs(30));
    assert_eq!(defaults.refresh_every, Some(Duration::from_secs(1)));
    let set = with_settings(&[
        ("index.translog.flush_threshold_size", "1mb"),
        ("index.translog.generation_threshold_size", "2kb"),
        ("index.search.idle.after", "1m"),
        ("index.refresh_interval", "-1"),
        ("index.knn.advanced.approximate_threshold", "-1"),
    ]);
    let read = knobs(Some(&set), &copy.shard);
    assert_eq!(read.faiss_build_threshold, Some(-1));
    assert_eq!(read.flush_threshold, 1 << 20);
    assert_eq!(read.generation_threshold, 2 << 10);
    assert_eq!(
        read.sync_every,
        Duration::from_secs(30),
        "not an index setting"
    );
    assert_eq!(read.search_idle, Duration::from_secs(60));
    assert_eq!(read.refresh_every, None);
    let unreadable = with_settings(&[
        ("index.translog.flush_threshold_size", "lots"),
        ("index.search.idle.after", "soon"),
        ("index.knn.advanced.approximate_threshold", "-2"),
    ]);
    let in_state = Knobs {
        faiss_build_threshold: Some(0),
        ..defaults
    };
    assert_eq!(knobs(Some(&unreadable), &copy.shard), in_state);
    let mut other = copy.shard.clone();
    other.index.uuid = "another".to_owned();
    assert_eq!(
        knobs(Some(&set), &other),
        defaults,
        "another index's settings"
    );
}

#[test]
fn a_translog_past_its_threshold_is_flushed_once() {
    let root = TempDir::new("stock-upkeep-size");
    let (stock, shard) = open_primary(&root);
    let now = Instant::now();
    let small = Knobs {
        flush_threshold: 1 << 10,
        ..Knobs::default()
    };
    assert!(!tend(&stock, &shard, Knobs::default(), now).flushed);
    bulk(
        &stock,
        (0..30).map(|n| index(&format!("d{n}"), n)).collect(),
    );
    assert!(uncommitted(&stock, &shard));
    assert!(
        !tend(&stock, &shard, Knobs::default(), now).flushed,
        "under 512mb"
    );
    assert!(tend(&stock, &shard, small, now).flushed);
    assert!(!uncommitted(&stock, &shard));
    assert!(
        !tend(&stock, &shard, small, now).flushed,
        "no flush after a flush"
    );
}

#[test]
fn a_large_open_generation_is_rolled() {
    let root = TempDir::new("stock-upkeep-roll");
    let (stock, shard) = open_primary(&root);
    bulk(&stock, vec![index("d0", 1), index("d1", 2)]);
    let knobs = Knobs {
        generation_threshold: 1,
        ..Knobs::default()
    };
    let done = tend(&stock, &shard, knobs, Instant::now());
    assert!(done.rolled && !done.flushed, "{done:?}");
}

#[test]
fn a_copy_written_nothing_for_five_minutes_is_flushed_once() {
    let root = TempDir::new("stock-upkeep-idle");
    let (stock, shard) = open_primary(&root);
    let start = Instant::now();
    let knobs = Knobs::default();
    tend(&stock, &shard, knobs, start);
    bulk(&stock, vec![index("d0", 1)]);
    // The write is seen at the next pass, which starts the idle clock.
    assert!(!tend(&stock, &shard, knobs, start).flushed);
    let almost = start + SHARD_INACTIVE - Duration::from_secs(1);
    assert!(!tend(&stock, &shard, knobs, almost).flushed);
    assert!(uncommitted(&stock, &shard));
    let idle = start + SHARD_INACTIVE;
    assert!(tend(&stock, &shard, knobs, idle).flushed);
    assert!(!uncommitted(&stock, &shard));
    let later = idle + SHARD_INACTIVE;
    assert!(
        !tend(&stock, &shard, knobs, later).flushed,
        "once an idle spell"
    );
}

#[test]
fn only_a_copy_searched_lately_is_refreshed_in_the_background() {
    let root = TempDir::new("stock-upkeep-refresh");
    let (stock, shard) = open_primary(&root);
    let knobs = Knobs::default();
    let now = Instant::now();
    bulk(&stock, vec![index("d0", 1)]);
    assert!(
        !tend(&stock, &shard, knobs, now).refreshed,
        "never searched"
    );
    let slot = stock.slot(&shard).unwrap();
    let searched = now;
    lock(&slot).upkeep.searched = Some(searched);
    let due = searched + Duration::from_secs(1);
    let reader = || {
        lock(&slot)
            .with(|s| {
                s.shard()
                    .last_reader()
                    .map(|r| r.reader_cache_helper().key())
            })
            .flatten()
    };
    let before = reader();
    assert!(tend(&stock, &shard, knobs, due).refreshed);
    assert_ne!(
        reader(),
        before,
        "the write is searched without a search's refresh"
    );
    assert!(
        !tend(&stock, &shard, knobs, due).refreshed,
        "not again within its interval"
    );
    let idle = searched + knobs.search_idle;
    assert!(!tend(&stock, &shard, knobs, idle).refreshed, "search idle");
    let never = Knobs {
        refresh_every: None,
        ..knobs
    };
    assert!(!tend(&stock, &shard, never, due + Duration::from_secs(5)).refreshed);
    // An interval set on the index refreshes a copy searched or not.
    let explicit = Knobs {
        explicit_refresh: true,
        ..knobs
    };
    bulk(&stock, vec![index("d1", 2)]);
    let much_later = idle + Duration::from_secs(60);
    assert!(tend(&stock, &shard, explicit, much_later).refreshed);
}

#[test]
fn a_recovering_or_closed_copy_is_left_alone() {
    let root = TempDir::new("stock-upkeep-closed");
    let (stock, shard) = open_primary(&root);
    let slot = stock.slot(&shard).unwrap();
    stock.close(&shard);
    assert_eq!(
        stock.tend((&shard, &slot), Knobs::default(), Instant::now()),
        Tended::default()
    );
    assert!(stock.upkeep(Instant::now()).is_empty());
    // A replica whose recovery has not opened its engine yet.
    let recovering = Arc::new(std::sync::Mutex::new(super::slot::Slot::recovering(
        &root.path().join("recovering"),
        "r0",
    )));
    assert_eq!(
        stock.tend((&shard, &recovering), Knobs::default(), Instant::now()),
        Tended::default()
    );
}

#[test]
fn a_copy_opened_with_operations_no_flush_committed_goes_idle_too() {
    let root = TempDir::new("stock-upkeep-opened");
    let (stock, shard) = open_primary(&root);
    bulk(&stock, vec![index("d0", 1)]);
    let start = Instant::now();
    // The first pass sees the write it never saw happen.
    assert!(!tend(&stock, &shard, Knobs::default(), start).flushed);
    assert!(tend(&stock, &shard, Knobs::default(), start + SHARD_INACTIVE).flushed);
}

#[test]
fn a_primary_syncs_its_global_checkpoint_to_a_copy_that_lags_it() {
    let root = TempDir::new("stock-upkeep-sync");
    let (_copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, handlers) = leader(&root, with_replica(), &network);
    // A replica known at no checkpoint yet is owed one at once.
    let now = Instant::now();
    // Its leases are owed a sync at once too, queued until run.
    assert_eq!(
        primary.upkeep(now),
        vec![(shard(), Owed::Leases), (shard(), Owed::Checkpoint)]
    );
    assert!(primary.sync_global_checkpoint(&shard()));
    shard_bulk(&handlers, &["d0", "d1"]).unwrap();
    // The replica answered knowing the checkpoint from before the bulk.
    let later = now + Duration::from_secs(30);
    assert_eq!(primary.upkeep(later), vec![(shard(), Owed::Checkpoint)]);
    assert!(primary.upkeep(later).is_empty(), "checked once an interval");
    let queued = later + Duration::from_secs(30);
    assert!(primary.upkeep(queued).is_empty(), "queued once until sent");
    assert!(primary.sync_global_checkpoint(&shard()));
    let sent = network.sent(GLOBAL_CHECKPOINT_SYNC_REPLICA);
    assert_eq!(sent.len(), 2);
    let phase = read_concrete(
        &mut Input::new(&sent[1].1),
        true,
        GlobalCheckpointSyncRequest::read,
    )
    .unwrap();
    assert_eq!(phase.target_allocation_id, "r1");
    assert_eq!(phase.replica.unwrap().global_checkpoint, 1);
    // The copy's answer is taken: nothing is owed at the next interval.
    let next = queued + Duration::from_secs(30);
    assert!(primary.upkeep(next).is_empty());
}

#[test]
fn a_primarys_leases_are_owed_a_sync_again_an_interval_after_one_ran() {
    let root = TempDir::new("stock-upkeep-leases");
    let (_copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, _handlers) = leader(&root, with_replica(), &network);
    let now = Instant::now();
    let leases = |owed: Vec<(ShardId, Owed)>| owed.contains(&(shard(), Owed::Leases));
    assert!(leases(primary.upkeep(now)));
    assert!(primary.sync_retention_leases(&shard(), 1_000));
    assert!(!leases(primary.upkeep(now + Duration::from_secs(29))));
    assert!(leases(primary.upkeep(now + Duration::from_secs(30))));
}

#[test]
fn a_primary_alone_owes_no_sync() {
    let root = TempDir::new("stock-upkeep-alone");
    let (stock, shard) = open_primary(&root);
    bulk(&stock, vec![index("d0", 1)]);
    assert!(!tend(&stock, &shard, Knobs::default(), Instant::now()).sync);
    assert!(!stock.sync_global_checkpoint(&shard), "no copy to ask");
}

#[test]
fn the_threads_send_a_sync_owed_and_end_with_the_copies() {
    let root = TempDir::new("stock-upkeep-threads");
    let (_copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, handlers) = leader(&root, with_replica(), &network);
    shard_bulk(&handlers, &["d0", "d1"]).unwrap();
    start(&primary);
    let until = Instant::now() + Duration::from_secs(10);
    while network.sent(GLOBAL_CHECKPOINT_SYNC_REPLICA).is_empty()
        || network
            .sent(RETENTION_LEASE_BACKGROUND_SYNC_REPLICA)
            .is_empty()
    {
        assert!(Instant::now() < until, "no sync sent");
        std::thread::sleep(Duration::from_millis(20));
    }
    let weak = Arc::downgrade(&primary);
    drop((primary, handlers));
    // The threads hold the copies only while they look at them.
    let until = Instant::now() + Duration::from_secs(10);
    while weak.strong_count() > 0 {
        assert!(Instant::now() < until, "the copies are still held");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_copy_whose_flush_fails_its_engine_is_let_go() {
    let root = TempDir::new("stock-upkeep-fails");
    let (stock, shard) = open_primary(&root);
    let start = Instant::now();
    tend(&stock, &shard, Knobs::default(), start);
    bulk(&stock, vec![index("d0", 1)]);
    tend(&stock, &shard, Knobs::default(), start);
    // A file where the translog directory is: the idle flush cannot roll.
    let translog = stock.dir(&shard).join("translog");
    std::fs::remove_dir_all(&translog).unwrap();
    std::fs::write(&translog, b"in the way").unwrap();
    let done = tend(&stock, &shard, Knobs::default(), start + SHARD_INACTIVE);
    assert!(!done.flushed);
    assert!(stock.slot(&shard).is_none(), "let go");
    assert_eq!(stock.take_lost().len(), 1);
}

#[test]
fn a_primary_handing_off_owes_no_sync() {
    let root = TempDir::new("stock-upkeep-handoff");
    let (_copy, replica_handlers) = replica(&root);
    let network = Network::new(Replica::Takes(replica_handlers), false);
    let (primary, _handlers) = leader(&root, with_replica(), &network);
    let slot = primary.slot(&shard()).unwrap();
    let started = lock(&slot).group.as_mut().unwrap().start_handoff("r1");
    assert!(started.is_ok(), "{started:?}");
    assert!(primary.upkeep(Instant::now()).is_empty());
    lock(&slot).group.as_mut().unwrap().complete_handoff("r1");
    assert!(
        primary
            .upkeep(Instant::now() + Duration::from_secs(30))
            .is_empty()
    );
    // Relocated: the sync takes no permit and sends nothing.
    assert!(!primary.sync_global_checkpoint(&shard()));
    assert!(network.sent(GLOBAL_CHECKPOINT_SYNC_REPLICA).is_empty());
}

#[test]
fn a_copy_s_writer_follows_the_build_threshold_the_state_sets() {
    let root = TempDir::new("stock-upkeep-threshold");
    let (stock, shard) = open_primary(&root);
    let threshold = |stock: &StockShards| {
        let slot = stock.slot(&shard).unwrap();
        lock(&slot)
            .with(|s| {
                let kept = s.schema().format.stock_faiss_build_threshold;
                assert_eq!(
                    kept,
                    s.shard().stock_faiss_build_threshold(),
                    "the writer's"
                );
                kept
            })
            .unwrap()
    };
    assert_eq!(threshold(&stock), 0);
    let set = |t| Knobs {
        faiss_build_threshold: t,
        ..Knobs::default()
    };
    tend(&stock, &shard, set(Some(500)), Instant::now());
    assert_eq!(threshold(&stock), 500);
    tend(&stock, &shard, set(None), Instant::now());
    assert_eq!(threshold(&stock), 500, "an index not in the state keeps it");
    tend(&stock, &shard, set(Some(-1)), Instant::now());
    assert_eq!(threshold(&stock), -1);
}
