//! ADR 0219: a role charges what its shards hold to its `writer_shards`
//! pool; one that reserves refuses writes while that is past the pool, and
//! a shard let go of gives its bytes back.

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::writer::Closed;
use oss_writer::bulk::ItemResult;

use super::{create, info, published_at, rig, write};

fn pool(bytes: usize) -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::WriterShards, bytes)
            .unwrap(),
    )
}

/// Writes and refreshes one document under a role charging `reserve`ly
/// to a 64-byte pool, then lets the shard go; whether writes were refused
/// once the flush landed.
fn flush_past_a_small_pool(reserve: bool) -> bool {
    let r = rig(true);
    // Room for the empty shard's open, never for what it writes.
    let budget = pool(64);
    r.role.set_shard_memory(&budget, reserve, 0);
    create(&r, "logs", "u1");
    assert!(matches!(
        write(&r.role, "logs", "1"),
        ItemResult::Written { .. }
    ));
    assert_eq!(r.role.refresh(&info("logs", "u1"), 0), Ok(()));
    let held = budget.in_use(Pool::WriterShards);
    assert!(held > 64, "a flush is charged past the pool: {held}");
    let full = r.role.shard_memory_full();
    published_at(&r, 5_000);
    let closed = r.role.close_shard("u1", 0);
    assert!(
        matches!(closed, Closed::GivenBack | Closed::Released),
        "{closed:?}"
    );
    assert_eq!(
        budget.in_use(Pool::WriterShards),
        0,
        "a closed shard holds nothing"
    );
    assert!(!r.role.shard_memory_full());
    full
}

#[test]
fn a_reserving_role_refuses_writes_while_its_shards_hold_more_than_the_pool() {
    assert!(flush_past_a_small_pool(true));
}

#[test]
fn a_counting_role_refuses_nothing() {
    assert!(!flush_past_a_small_pool(false));
}
