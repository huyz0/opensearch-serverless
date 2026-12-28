//! docs/specs/metadata-on-state/SPEC.md AC-6: shard heads go through the
//! state store. On in-memory state the same takes, refusals, releases and
//! removals give the same answers, no head reaches the object store, and
//! each head request the bucket made is one state operation.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_blob::state::{MemState, MeteredState, StateCounts, StateStore};
use oss_cluster::heads::{Acquisition, HeadRegisters, ShardHeadStore};
use oss_cluster::{LeaseClock, LivenessOracle};

use crate::leases::{BASE, Fleet, TTL, lease};

fn stores(fleet: &Fleet, state: Option<&Arc<dyn StateStore>>) -> (ShardHeadStore, HeadRegisters) {
    let store: Arc<dyn BlobStore> = fleet.store.clone();
    let clock: Arc<dyn LeaseClock> = fleet.clock.clone();
    let oracle = Arc::new(LivenessOracle::new(Arc::new(fleet.node())));
    let mut heads = ShardHeadStore::new(Arc::clone(&store), BASE, clock, TTL, oracle).unwrap();
    let mut registers = HeadRegisters::new(store, BASE).unwrap();
    if let Some(state) = state {
        heads = heads.with_state(Arc::clone(state));
        registers = registers.with_state(Arc::clone(state));
    }
    (heads, registers)
}

fn outcome(a: Acquisition) -> String {
    match a {
        Acquisition::Won { head, taken_from } => format!(
            "won term {} from {taken_from:?} owner {:?}",
            head.term, head.owner_node_id
        ),
        Acquisition::HeldByAnother(head) => format!("held by {:?}", head.owner_node_id),
    }
}

/// Takes, refuses, releases, takes over, reads and removes heads, writing
/// down every answer.
fn script(fleet: &Fleet, heads: &ShardHeadStore, registers: &HeadRegisters) -> Vec<String> {
    let mut seen = Vec::new();
    fleet.node().renew(&lease("n1")).unwrap();
    seen.push(outcome(
        heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap(),
    ));
    seen.push(outcome(
        heads.acquire("logs", 1, "n1", "en1", Some("u1")).unwrap(),
    ));
    seen.push(outcome(
        heads.acquire("logs", 0, "n2", "en2", Some("u1")).unwrap(),
    ));
    seen.push(format!(
        "released {}",
        heads.release("logs", 0, "n1", "en1", 1, "u1").unwrap()
    ));
    seen.push(outcome(
        heads.acquire("logs", 0, "n2", "en2", Some("u1")).unwrap(),
    ));
    seen.push(format!(
        "read {:?}",
        heads
            .read("logs", 0)
            .unwrap()
            .map(|h| (h.term, h.owner_node_id))
    ));
    let all = registers.read_all_of("logs", 2, "u1").unwrap();
    seen.push(format!("heads {}", all.len()));
    registers.release_all_of("logs", 2, "u1").unwrap();
    seen.push(format!(
        "after release {:?}",
        heads.read("logs", 1).unwrap().map(|h| h.owner_node_id)
    ));
    let all = registers.read_all_of("logs", 2, "u1").unwrap();
    registers.delete_if_unchanged("logs", &all).unwrap();
    seen.push(format!("gone {:?}", heads.read("logs", 0).unwrap()));
    seen
}

fn heads_in_bucket(fleet: &Fleet) -> usize {
    let mut n = 0;
    fleet
        .store
        // LIST: a test counting what is left under the heads' prefix.
        .list_prefix(&format!("{BASE}shards/"), None, 1000, &mut |_, _| n += 1)
        .unwrap();
    n
}

#[test]
fn heads_on_a_state_store_answer_as_on_the_bucket_with_none_in_it() {
    let bucket = Fleet::new();
    let (heads, registers) = stores(&bucket, None);
    let before = bucket.total();
    let on_bucket = script(&bucket, &heads, &registers);
    let bucket_requests = bucket.total() - before;

    let fleet = Fleet::new();
    let counts = Arc::new(StateCounts::new("memory"));
    let mem = Arc::new(MemState::new(1 << 20));
    let state: Arc<dyn StateStore> = Arc::new(MeteredState::new(mem.clone(), Arc::clone(&counts)));
    let (heads, registers) = stores(&fleet, Some(&state));
    let before = fleet.total();
    let on_state = script(&fleet, &heads, &registers);
    let lease_requests = fleet.total() - before;

    assert_eq!(on_state, on_bucket);
    assert!(on_state[0].starts_with("won term 1"), "{on_state:?}");
    assert!(on_state[2].starts_with("held by"), "{on_state:?}");
    assert_eq!(on_state[3], "released true");
    assert_eq!(on_state[8], "gone None");
    assert_eq!(heads_in_bucket(&fleet), 0);
    // Every head request moved to state; the leases stayed in the bucket.
    assert!(counts.total() > 10);
    assert_eq!(counts.total() + lease_requests, bucket_requests);
}
