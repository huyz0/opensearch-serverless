//! docs/specs/metadata-on-state/SPEC.md AC-14: with the catalog in another
//! register store, an orphan's container is judged by the descriptors there
//! and its commit register there is removed with its blobs.

use super::*;
use oss_blob::state::{MemState, StateStore};

#[test]
fn an_orphans_commit_register_held_elsewhere_goes_with_its_blobs() {
    let rig = Rig::new();
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let descriptors = DescriptorStore::new(rig.store(), BASE, DeleteMode::Conditional)
        .unwrap()
        .with_state(Arc::clone(&state));
    descriptors
        .create(&IndexRecord::new("logs", U1, 1), 1, &mut vec![0u8; 1 << 16])
        .unwrap();
    for (index, uuid) in [("logs", U1), ("gone", U3)] {
        let container = name(index, uuid, 0);
        rig.put(&format!("d/segments/{container}/a"), b"x");
        state
            .create(&format!("d/segments/{container}/manifest"), b"m")
            .unwrap();
    }
    let (pit, snap) = rig.sources();
    let done = Sweeper::new(rig.emulator.as_ref(), &descriptors, BASE, LIVE, &pit, &snap)
        .slice(100)
        .unwrap();
    assert_eq!((done.containers, done.orphans), (2, 1));
    assert!(rig.exists(&name("logs", U1, 0)));
    assert!(!rig.exists(&name("gone", U3, 0)));
    let held = |container: String| {
        state
            .read(&format!("d/segments/{container}/manifest"), &mut [0u8; 16])
            .unwrap()
            .is_some()
    };
    assert!(held(name("logs", U1, 0)), "a live index keeps its commit");
    assert!(
        !held(name("gone", U3, 0)),
        "the orphan's commit is left behind"
    );
}

#[test]
fn a_dry_run_leaves_a_commit_register_held_elsewhere() {
    let rig = Rig::new();
    let state: Arc<dyn StateStore> = Arc::new(MemState::new(1 << 20));
    let descriptors = DescriptorStore::new(rig.store(), BASE, DeleteMode::Conditional)
        .unwrap()
        .with_state(Arc::clone(&state));
    let container = name("gone", U3, 0);
    let commit = format!("d/segments/{container}/manifest");
    rig.put(&format!("d/segments/{container}/a"), b"x");
    state.create(&commit, b"m").unwrap();
    let (pit, snap) = rig.sources();
    let dry = Config {
        dry_run: true,
        ..LIVE
    };
    let done = Sweeper::new(rig.emulator.as_ref(), &descriptors, BASE, dry, &pit, &snap)
        .slice(100)
        .unwrap();
    assert_eq!(done.orphans, 1);
    assert!(rig.exists(&container));
    assert!(state.read(&commit, &mut [0u8; 16]).unwrap().is_some());
}
