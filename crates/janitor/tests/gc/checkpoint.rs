use super::*;
use oss_blob::SwapOutcome;
use oss_blob::emulator::hold::Release;
use oss_janitor::gc::Checkpoint;
use std::time::Duration;

fn slot(rig: &Rig) -> Checkpoint<'_> {
    Checkpoint::new(&rig.store, BASE, SHARD).unwrap()
}

fn merged() -> (Rig, u64) {
    let mut rig = Rig::new();
    rig.checkpoints = true;
    rig.blob("t=1/a");
    rig.blob("t=1/b");
    rig.manifest(1, &[("a", whole("t=1"))]);
    let mut buf = [0; 4096];
    let generation = slot(&rig).capture(10, &mut buf).unwrap();
    let key = SHARD.manifest_key(BASE).unwrap();
    let old = rig.store.read_register(&key, &mut buf).unwrap().unwrap();
    let next = encode_manifest(2, Some("n2"), &[], -1, -1).unwrap();
    assert!(matches!(
        rig.store
            .swap_register(&key, old.generation, &next)
            .unwrap(),
        SwapOutcome::Applied(_)
    ));
    let before = rig.store.meter().total();
    assert_eq!(rig.sweep(LIVE).watching, 2);
    assert_eq!(rig.store.meter().total() - before, 2);
    (rig, generation)
}

#[test]
fn checkpoint_retired_before_reclaim() {
    let (mut rig, generation) = merged();
    let before = rig.store.meter().total();
    assert_eq!(rig.sweep(LIVE).deleted.len(), 2);
    assert_eq!(rig.store.meter().total() - before, 5);
    assert!(slot(&rig).acquire(generation, 20, &mut [0; 4096]).is_err());
}

#[test]
fn checkpoint_acquisition_wins_between_read_and_retirement() {
    let (mut rig, generation) = merged();
    let hold = rig.store.hold_next(S3Op::Delete, 1).remove(0);
    let slot = Checkpoint::new(&rig.store, BASE, SHARD).unwrap();
    std::thread::scope(|scope| {
        let pending = scope.spawn(|| {
            Collector::new(&rig.store, BASE, &rig.pins, &|| 2000, LIVE)
                .with_checkpoints()
                .sweep(SHARD, &mut rig.memory, &mut [0; 4096])
        });
        assert!(hold.wait_arrived(Duration::from_secs(5)));
        let acquired = slot
            .acquire(generation, 50, &mut [0; 4096])
            .map(|(token, _)| token);
        hold.release(Release::Land);
        acquired.unwrap();
        assert!(pending.join().unwrap().is_err());
    });
    assert!(rig.exists("t=1/a") && rig.exists("t=1/b"));
    assert_eq!(rig.sweep(LIVE).deleted, [format!("{PATH}t=1/b")]);
}

#[test]
fn checkpoint_holds_leave_capacity_for_garbage_and_restart_grace() {
    let (mut rig, generation) = merged();
    let (token, _) = slot(&rig).acquire(generation, 20, &mut [0; 4096]).unwrap();
    let config = Config {
        max_watched: 1,
        max_pinned: 1,
        ..LIVE
    };
    rig.memory = Memory::new();
    assert_eq!(rig.sweep(config).watching, 1);
    assert_eq!(rig.sweep(config).pin_kept, 1);
    assert_eq!(rig.sweep(config).deleted, [format!("{PATH}t=1/b")]);
    assert!(slot(&rig).release(token).unwrap());
    assert!(rig.sweep(config).deleted.is_empty());
    assert_eq!(rig.sweep(config).deleted, [format!("{PATH}t=1/a")]);
}

#[test]
fn checkpoint_retirement_wins_over_a_delayed_acquisition() {
    let (mut rig, generation) = merged();
    let hold = rig.store.hold_next(S3Op::Put, 1).remove(0);
    let slot = Checkpoint::new(&rig.store, BASE, SHARD).unwrap();
    std::thread::scope(|scope| {
        let pending = scope.spawn(|| slot.acquire(generation, 90, &mut [0; 4096]).is_ok());
        assert!(hold.wait_arrived(Duration::from_secs(5)));
        let deleted = Collector::new(&rig.store, BASE, &rig.pins, &|| 2000, LIVE)
            .with_checkpoints()
            .sweep(SHARD, &mut rig.memory, &mut [0; 4096]);
        hold.release(Release::Land);
        assert_eq!(deleted.unwrap().deleted.len(), 2);
        assert!(!pending.join().unwrap());
    });
}

#[test]
fn checkpoint_unrelated_deletion_leaves_capture_available() {
    let (mut rig, generation) = merged();
    rig.pins.set(Pinned::Blobs(vec![format!("{PATH}t=1/a")]));
    assert_eq!(rig.sweep(LIVE).deleted, [format!("{PATH}t=1/b")]);
    let mut buf = [0; 4096];
    let (_, manifest) = slot(&rig).acquire(generation, 40, &mut buf).unwrap();
    assert_eq!(oss_format::CommitManifest::parse(manifest).unwrap().term, 1);
}

#[test]
fn checkpoint_request_budget_and_absent_slot() {
    let (mut rig, generation) = merged();
    assert!(slot(&rig).release(generation).unwrap());
    let before = rig.store.meter().total();
    assert_eq!(rig.sweep(LIVE).deleted.len(), 2);
    assert_eq!(rig.store.meter().total() - before, 4);
    let mut buf = [0; 4096];
    let before = rig.store.meter().total();
    let captured = slot(&rig).capture(100, &mut buf).unwrap();
    assert_eq!(rig.store.meter().total() - before, 3);
    let (token, _) = slot(&rig).acquire(captured, 101, &mut buf).unwrap();
    assert_eq!(rig.store.meter().total() - before, 5);
    assert!(slot(&rig).release(token).unwrap());
    assert_eq!(rig.store.meter().total() - before, 6);
}

#[test]
fn checkpoint_dry_run_and_failed_retirement_preserve_the_batch() {
    let (mut rig, generation) = merged();
    assert_eq!(
        rig.sweep(Config {
            dry_run: true,
            ..LIVE
        })
        .would_delete
        .len(),
        2
    );
    assert_eq!(rig.count(S3Op::Delete), 0);
    rig.store.fail_next(S3Op::Delete, 1);
    assert!(rig.try_sweep(LIVE).is_err());
    assert!(rig.exists("t=1/a") && rig.exists("t=1/b"));
    assert!(slot(&rig).acquire(generation, 20, &mut [0; 4096]).is_ok());
    assert!(
        rig.try_sweep(Config {
            max_pinned: 0,
            ..LIVE
        })
        .is_err()
    );
}

#[test]
fn checkpoint_delete_failure_after_retirement_is_retryable() {
    let (mut rig, generation) = merged();
    let holds = rig.store.hold_next(S3Op::Delete, 2);
    holds[0].release(Release::Land);
    holds[1].release(Release::Fail);
    assert!(rig.try_sweep(LIVE).is_err());
    assert!(rig.exists("t=1/a"));
    assert!(slot(&rig).acquire(generation, 20, &mut [0; 4096]).is_err());
    assert_eq!(rig.sweep(LIVE).deleted.len(), 2);
}

#[test]
fn checkpoint_lost_responses_recover_only_for_the_same_operation() {
    let rig = Rig::new();
    rig.manifest(1, &[]);
    let checkpoint = slot(&rig);
    let mut buf = [0; 4096];
    let holds = rig.store.hold_next(S3Op::Put, 2);
    holds[0].release(Release::Land);
    holds[1].release(Release::LandThenFail);
    assert!(checkpoint.capture(1, &mut buf).is_err());
    assert!(checkpoint.capture(2, &mut buf).is_err());
    let generation = checkpoint.capture(1, &mut buf).unwrap();
    rig.store.lose_response_next(S3Op::Put, 1);
    assert!(checkpoint.acquire(generation, 3, &mut buf).is_err());
    assert!(checkpoint.acquire(generation, 4, &mut buf).is_err());
    let (token, bytes) = checkpoint.acquire(generation, 3, &mut buf).unwrap();
    assert_eq!(oss_format::CommitManifest::parse(bytes).unwrap().term, 1);
    assert!(checkpoint.release(token).unwrap());
}

#[test]
fn checkpoint_rejects_packs_and_unreadable_records() {
    let rig = Rig::new();
    rig.manifest(
        1,
        &[(
            "a",
            FileLocation::NodePacked {
                node: "node",
                epoch: 1,
                ordinal: 1,
                offset: 0,
                length: 5,
            },
        )],
    );
    assert!(slot(&rig).capture(1, &mut [0; 4096]).is_err());
    let (mut rig, generation) = merged();
    let key = "d/checkpoints-v1/segments/logs#u1#0/slot";
    for value in [vec![4; 17], vec![0]] {
        let current = rig
            .store
            .read_register(key, &mut [0; 4096])
            .unwrap()
            .unwrap();
        rig.store
            .swap_register(key, current.generation, &value)
            .unwrap();
        assert!(rig.try_sweep(LIVE).is_err());
        assert!(rig.exists("t=1/a"));
    }
    assert!(!slot(&rig).release(generation).unwrap());
}

#[test]
fn checkpoint_capture_uses_bounded_scratch_and_retries_reservation() {
    let rig = Rig::new();
    let checkpoint = slot(&rig);
    let mut buf = [0; 4096];
    assert!(checkpoint.capture(1, &mut []).is_err());
    assert!(checkpoint.capture(1, &mut buf).is_err());
    rig.manifest(1, &[]);
    let len = encode_manifest(1, Some("n1"), &[], -1, -1).unwrap().len() + 17;
    assert!(checkpoint.capture(1, &mut buf[..len - 1]).is_err());
    assert!(checkpoint.capture(1, &mut buf[..len]).is_ok());
}

#[test]
fn checkpoint_abandoned_reservation_does_not_block_gc() {
    let (mut rig, generation) = merged();
    assert!(slot(&rig).release(generation).unwrap());
    assert!(slot(&rig).capture(1, &mut [0; 17]).is_err());
    assert_eq!(rig.sweep(LIVE).deleted.len(), 2);
    assert!(slot(&rig).capture(2, &mut [0; 4096]).is_ok());
}

#[test]
fn checkpoint_hold_survives_restart_and_releases_only_its_generation() {
    let (mut rig, generation) = merged();
    let (token, _) = slot(&rig).acquire(generation, 20, &mut [0; 4096]).unwrap();
    rig.memory = Memory::new();
    rig.sweep(LIVE);
    assert_eq!(rig.sweep(LIVE).deleted, [format!("{PATH}t=1/b")]);
    assert!(rig.exists("t=1/a"));
    assert!(slot(&rig).release(token).unwrap());
    let next = slot(&rig).capture(10, &mut [0; 4096]).unwrap();
    assert!(!slot(&rig).release(token).unwrap());
    let (new_token, _) = slot(&rig).acquire(next, 30, &mut [0; 4096]).unwrap();
    assert!(slot(&rig).release(new_token).unwrap());
    rig.sweep(LIVE);
    assert!(rig.exists("t=1/a"));
    rig.sweep(LIVE);
    assert!(!rig.exists("t=1/a"));
}
