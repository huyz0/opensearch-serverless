//! docs/specs/metadata-on-state/SPEC.md AC-16: a reader over a store that
//! names a register store reads the descriptor and the commit there, and
//! only the segment bytes from the object store.

use std::sync::Arc;

use oss_blob::state::{MemState, MeteredState, StateCounts, StateOp, StateStore};
use oss_blob::{BlobStore, ByteRange, S3Op};
use oss_format::{Register, ShardRef, descriptor_key};
use oss_reader::{ShardFiles, open_shard};

use crate::{BASE, INDEX, cache, counts, loaded, pooled, since};

/// The fixture's descriptor and commit register moved into `state`.
fn moved(
    state: &Arc<MemState>,
    counts: &Arc<StateCounts>,
) -> Arc<oss_blob::PooledStore<oss_blob::Emulator>> {
    let probe = loaded(pooled());
    let descriptor = descriptor_key(BASE, INDEX).unwrap();
    let read = |key: &str| {
        let mut out = Vec::new();
        probe
            .get(key, ByteRange::Full, &mut |c: &[u8]| {
                out.extend_from_slice(c);
                Ok(())
            })
            .unwrap();
        out
    };
    let blob = read(&descriptor);
    let record = Register::parse(&blob).unwrap().value.to_vec();
    let commit = ShardRef {
        index: INDEX,
        uuid: "fixture-uuid-0000000",
        shard: 0,
    }
    .manifest_key(BASE)
    .unwrap();
    let commit_blob = read(&commit);
    state.create(&descriptor, &record).unwrap();
    state
        .create(&commit, Register::parse(&commit_blob).unwrap().value)
        .unwrap();
    let held: Arc<dyn StateStore> = Arc::new(MeteredState::new(state.clone(), Arc::clone(counts)));
    let store = loaded(pooled()).with_registers(held);
    store.store().delete(&descriptor).unwrap();
    store.store().delete(&commit).unwrap();
    Arc::new(store)
}

#[test]
fn a_shard_opens_from_registers_held_elsewhere() {
    let state = Arc::new(MemState::new(1 << 24));
    let reads = Arc::new(StateCounts::new("mem"));
    let store = moved(&state, &reads);
    let before = counts(&store);
    let files = ShardFiles::open(&store, BASE, INDEX, 0).expect("open");
    assert_eq!(files.term, 2);
    // The descriptor and the commit, one read each.
    assert_eq!(reads.count(StateOp::Read), 2);
    assert_eq!(
        since(&store, before),
        [],
        "no register read reaches the bucket"
    );
    let shard = open_shard(store.clone(), cache(), BASE, INDEX, 0).expect("open shard");
    assert_eq!(shard.reader.num_docs(), 5);
    let made = since(&store, before);
    assert!(made.iter().all(|(op, _)| *op == S3Op::GetRange), "{made:?}");
}
