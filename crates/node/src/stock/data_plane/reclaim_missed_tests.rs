//! The missed-delete walk over the in-process store: what it probes,
//! files and costs, and that the watermark never passes a delete not yet
//! filed.

use std::sync::atomic::AtomicI64;
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::ShardRef;
use oss_stock_cluster_state::ClusterState;

use super::super::super::support::{INDEX, without_logs};
use super::super::Next;
use super::super::tests::{
    BASE, Clock, exists, hybrid, intents_left, put, reclaim, reclaim_over, tidy, uuid,
};
use super::WATERMARK;

/// `state` with a second tombstone, of an index that was never `hybrid`.
fn with_stock_tombstone(mut state: ClusterState) -> ClusterState {
    use oss_stock_cluster_state::customs::common::Index;
    use oss_stock_cluster_state::customs::graveyard::{Graveyard, Tombstone};
    use oss_stock_cluster_state::customs::value::Value;
    let mut tombstones = super::super::super::deleted::tombstones(&state).to_vec();
    tombstones.push(Tombstone {
        index: Index {
            name: "stock-only".to_owned(),
            uuid: "s1".to_owned(),
        },
        delete_date_millis: 1_800_000,
    });
    state.metadata.customs.insert(
        Graveyard::NAME.to_owned(),
        Box::new(Graveyard { tombstones }),
    );
    state
}

#[test]
fn a_delete_no_member_saw_is_found_by_the_walk_and_the_watermark_spares_the_next() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let id = uuid(&live);
    let gone = with_stock_tombstone(without_logs(live.clone(), 21, true));
    let shard = ShardRef {
        index: INDEX,
        uuid: &id,
        shard: 0,
    };
    let segment = format!("{}_0.cfs", shard.base_path(BASE).unwrap());
    put(&store, &segment);
    put(&store, &shard.manifest_key(BASE).unwrap());
    let clock = Arc::new(Clock(AtomicI64::new(i64::MAX / 2)));
    // The member starts after the delete: its first state already lacks it.
    let one = reclaim(&store, "rust-1", &clock, gone.clone());
    one.saw(&gone);
    let heads = store.meter().count(S3Op::Head);
    tidy(&one);
    assert_eq!(
        store.meter().count(S3Op::Head),
        heads + 2,
        "one probe a tombstone past the watermark"
    );
    assert!(!exists(&store, &segment), "found, filed and reclaimed");
    assert!(!exists(&store, &shard.manifest_key(BASE).unwrap()));
    assert!(intents_left(&store).is_empty());
    let mut buf = [0u8; 64];
    let mark = store
        .read_register(&format!("{BASE}{WATERMARK}"), &mut buf)
        .unwrap()
        .unwrap();
    assert_eq!(&buf[..mark.len], b"1800000", "the newest tombstone");
    // The next member to take over reads the watermark and probes only the
    // tombstones within the clock skew window before it.
    let next = reclaim(&store, "rust-1", &clock, gone.clone());
    next.saw(&gone);
    let (total, heads) = (store.meter().total(), store.meter().count(S3Op::Head));
    tidy(&next);
    assert_eq!(
        store.meter().count(S3Op::Head),
        heads + 1,
        "the newest only"
    );
    assert_eq!(
        store.meter().total(),
        total + 3,
        "the watermark's GET, one probe and the intents' LIST"
    );
}

#[test]
fn the_watermark_never_passes_a_delete_not_yet_filed() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let id = uuid(&live);
    let gone = without_logs(live.clone(), 21, true);
    let shard = ShardRef {
        index: INDEX,
        uuid: &id,
        shard: 0,
    };
    put(&store, &shard.manifest_key(BASE).unwrap());
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    let applied = Arc::new(Mutex::new(Arc::new(live.clone())));
    let one = reclaim_over(&store, "rust-1", &clock, &applied);
    one.saw(&live);
    // The walk at takeover: nothing deleted yet, nothing to write.
    tidy(&one);
    let mark = || {
        let mut buf = [0u8; 64];
        store
            .read_register(&format!("{BASE}{WATERMARK}"), &mut buf)
            .unwrap()
            .map(|r| buf[..r.len].to_vec())
    };
    assert_eq!(mark(), None, "no tombstone yet");
    // A drain that reads a state this member has not noted yet leaves the
    // watermark below its tombstone.
    *applied.lock().unwrap() = Arc::new(gone.clone());
    one.schedule.lock().unwrap().next = Next::At(0);
    tidy(&one);
    assert_eq!(mark(), None, "not past a delete not yet filed");
    // The delete's filing fails.
    store.fail_next(S3Op::Put, 1);
    one.saw(&gone);
    assert!(intents_left(&store).is_empty(), "not filed");
    assert_eq!(one.schedule.lock().unwrap().next, Next::Unknown);
    assert_eq!(mark(), None, "the watermark holds");
    // The next pass walks again: it files the delete, then moves the
    // watermark to it.
    tidy(&one);
    assert_eq!(intents_left(&store).len(), 1, "filed by the walk");
    assert_eq!(mark(), Some(b"1".to_vec()));
}

#[test]
fn an_unreadable_watermark_blocks_no_reclaim_and_is_never_moved() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let id = uuid(&live);
    let gone = without_logs(live.clone(), 21, true);
    let shard = ShardRef {
        index: INDEX,
        uuid: &id,
        shard: 0,
    };
    put(&store, &shard.manifest_key(BASE).unwrap());
    // Shorter than a register's generation.
    put(&store, &format!("{BASE}{WATERMARK}"));
    let clock = Arc::new(Clock(AtomicI64::new(i64::MAX / 2)));
    let one = reclaim(&store, "rust-1", &clock, gone.clone());
    one.saw(&gone);
    tidy(&one);
    assert!(
        !exists(&store, &shard.manifest_key(BASE).unwrap()),
        "reclaimed"
    );
    assert_eq!(one.schedule.lock().unwrap().next, Next::Nothing);
    let mut body = Vec::new();
    store
        .get(
            &format!("{BASE}{WATERMARK}"),
            oss_blob::ByteRange::Full,
            &mut [0u8; 64],
            &mut |c: &[u8]| {
                body.extend_from_slice(c);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(body, b"x", "left for an operator");
}

#[test]
fn a_tombstone_of_an_index_never_seen_makes_the_next_pass_walk() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    let one = reclaim(&store, "rust-1", &clock, live.clone());
    one.saw(&live);
    one.saw(&live);
    tidy(&one);
    assert!(one.schedule.lock().unwrap().walked);
    assert_eq!(one.schedule.lock().unwrap().covered, Some(-1));
    // `stock-only` was created and deleted between two applied states:
    // whether it was hybrid is not known, so the watermark holds.
    one.saw(&with_stock_tombstone(live.clone()));
    let schedule = one.schedule.lock().unwrap();
    assert_eq!(schedule.next, Next::Unknown);
    assert!(!schedule.walked);
    assert_eq!(schedule.covered, None);
}

#[test]
fn another_members_watermark_write_makes_the_next_pass_walk() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let gone = without_logs(live.clone(), 21, true);
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    let one = reclaim(&store, "rust-1", &clock, gone.clone());
    one.saw(&gone);
    tidy(&one);
    let key = format!("{BASE}{WATERMARK}");
    let mut buf = [0u8; 64];
    let read = store.read_register(&key, &mut buf).unwrap().unwrap();
    store.swap_register(&key, read.generation, b"7").unwrap();
    let epoch = {
        let mut schedule = one.schedule.lock().unwrap();
        schedule.covered = Some(9);
        schedule.epoch
    };
    assert_eq!(one.advance(epoch), Ok(false), "a conflict walks again");
    assert_eq!(
        one.advance(epoch.wrapping_add(1)),
        Ok(false),
        "an epoch passed"
    );
}

#[test]
fn a_conflict_after_a_drain_leaves_the_member_to_walk_again() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let gone = without_logs(live.clone(), 21, true);
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    let one = reclaim(&store, "rust-1", &clock, gone.clone());
    one.saw(&gone);
    tidy(&one);
    assert!(one.schedule.lock().unwrap().walked);
    let key = format!("{BASE}{WATERMARK}");
    let mut buf = [0u8; 64];
    let read = store.read_register(&key, &mut buf).unwrap().unwrap();
    store.swap_register(&key, read.generation, b"0").unwrap();
    let epoch = {
        let mut schedule = one.schedule.lock().unwrap();
        schedule.covered = Some(9);
        schedule.epoch
    };
    let (drained, walked) = one.pass(&gone, (false, epoch), 5_000);
    one.settle(epoch, drained, walked);
    assert!(!one.schedule.lock().unwrap().walked, "walks again");
}

#[test]
fn a_walk_whose_epoch_passed_sets_nothing() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let live = hybrid();
    let gone = without_logs(live.clone(), 21, true);
    let clock = Arc::new(Clock(AtomicI64::new(5_000)));
    let one = reclaim(&store, "rust-1", &clock, gone.clone());
    one.saw(&gone);
    let epoch = one.schedule.lock().unwrap().epoch;
    assert_eq!(one.walk(&gone, epoch.wrapping_add(1)), Ok(false));
    assert_eq!(one.schedule.lock().unwrap().covered, None);
    let mut buf = [0u8; 64];
    let mark = store.read_register(&format!("{BASE}{WATERMARK}"), &mut buf);
    assert!(mark.unwrap().is_none(), "no watermark written");
}
