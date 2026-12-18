use super::*;
use oss_blob::state::{MemState, StateStore};
use oss_janitor::gc::Checkpoint;

/// The shard's commit, naming `t=1/a`, created in `state` only.
fn commit_in(state: &dyn StateStore) {
    let entries = [ManifestEntry {
        name: "a",
        location: whole("t=1").encode(),
        length: 5,
    }];
    let value = encode_manifest(2, Some("n1"), &entries, -1, -1).unwrap();
    state.create(&format!("{PATH}manifest"), &value).unwrap();
}

fn sweep_on(rig: &mut Rig, registers: &dyn StateStore) -> oss_janitor::gc::Sweep {
    let now = rig.now.get();
    let clock = move || now;
    Collector::new(&rig.store, BASE, &rig.pins, &clock, LIVE)
        .with_registers(registers)
        .sweep(SHARD, &mut rig.memory, &mut vec![0u8; 1 << 16])
        .unwrap()
}

#[test]
fn a_sweep_reads_the_commit_from_the_register_store_it_is_given() {
    let mut rig = Rig::new();
    let state = MemState::new(1 << 20);
    rig.blob("t=1/a");
    rig.blob("t=1/b");
    commit_in(&state);
    // The object store holds no commit, so a sweep over it does nothing.
    assert_eq!(rig.sweep(LIVE).outcome, Outcome::NoCommit);
    assert_eq!(rig.count(S3Op::List), 0);
    sweep_on(&mut rig, &state);
    let gone = sweep_on(&mut rig, &state);
    assert_eq!(gone.deleted, [format!("{PATH}t=1/b")]);
    assert!(rig.exists("t=1/a"));
    assert_eq!(rig.count(S3Op::List), 2);
}

#[test]
fn a_checkpoint_captures_the_commit_from_the_register_store_it_is_given() {
    let state = MemState::new(1 << 20);
    commit_in(&state);
    let mut buf = [0; 4096];
    let other = Rig::new();
    let bucket = Checkpoint::new(&other.store, BASE, SHARD).unwrap();
    assert!(
        bucket.capture(10, &mut buf).is_err(),
        "the bucket holds no commit"
    );
    let rig = Rig::new();
    let slot = Checkpoint::new(&rig.store, BASE, SHARD)
        .unwrap()
        .with_registers(&state);
    let generation = slot.capture(11, &mut buf).unwrap();
    let (_, commit) = slot.acquire(generation, 12, &mut buf).unwrap();
    assert!(!commit.is_empty());
}
