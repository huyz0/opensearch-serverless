use std::sync::Arc;

use oss_blob::{BlobStore, Emulator};

use super::super::super::shard_actions::refuse::shard_not_available;
use super::super::engine::Engine;
use super::lock;
use super::tests::{copy, held, hybrid, member, searched, write};

#[test]
fn only_a_primary_open_here_is_refreshed_and_never_by_opening_it() {
    let store = Arc::new(Emulator::new(1 << 30, 7));
    let state = hybrid();
    let one = member(&store, "member-1");
    let two = member(&store, "member-2");
    let shard = copy(&state, true).shard;
    one.writers.open(&state, &copy(&state, true)).unwrap();
    two.writers.open(&state, &copy(&state, false)).unwrap();
    assert!(write(&one.writers, "a").failure.is_none());
    one.writers.refresh(&shard).unwrap();
    assert_eq!(searched(&one.writers, &shard).0, 1);
    // Nothing new: a refresh makes no request.
    let requests = store.meter().total();
    one.writers.refresh(&shard).unwrap();
    assert_eq!(store.meter().total(), requests);
    // A primary assigned here still waiting for its head is not held: the
    // refresh neither takes the head nor goes to its holder.
    let index = shard.index.name.clone();
    lock(&two.writers.primaries).insert((index.clone(), 0), shard.index.uuid.clone());
    let refused = two.writers.refresh(&shard).unwrap_err();
    assert!(shard_not_available(&refused), "{refused:?}");
    assert!(!held(&two.writers, &state));
    assert_eq!(store.meter().total(), requests, "no read of the head");
    lock(&two.writers.primaries).remove(&(index, 0));
    // Let go of when the fence lets go, the primary is not reopened.
    let _ = one.writers.role.release_all();
    let refused = one.writers.refresh(&shard).unwrap_err();
    assert!(shard_not_available(&refused), "{refused:?}");
    assert!(!held(&one.writers, &state));
}
