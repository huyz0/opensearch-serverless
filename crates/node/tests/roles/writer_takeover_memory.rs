//! ADR 0219: a successor whose `writer_shards` pool cannot hold the commit
//! it would restore refuses the open and gives the head back, its term and
//! writers kept, so a successor with room still replays what it fenced.

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_writer::bulk::ItemResult;

use super::writer_takeover::{cluster, first_writer, node, registered_term, seq, takeover, write};

fn pool(bytes: usize) -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::WriterShards, bytes)
            .unwrap(),
    )
}

#[test]
fn a_successor_without_room_gives_the_head_back_and_one_with_room_replays() {
    let c = cluster();
    let one = first_writer(&c);
    let calls = Arc::new(AtomicUsize::new(0));
    let small = node(&c, "node-2", 2, true, Some(takeover(&c, &one, &calls)));
    let budget = pool(64);
    small.role.set_shard_memory(&budget, true, 0);
    let refused = write(&small.role, "c");
    let ItemResult::Failed { status, error } = &refused else {
        panic!("{refused:?}");
    };
    assert!(
        error.reason().contains("[writer_shards] circuit breaker")
            && error.reason().contains("PERMANENT"),
        "{status} {}",
        error.reason()
    );
    assert_eq!(
        budget.in_use(Pool::WriterShards),
        0,
        "a refusal holds nothing"
    );
    let heads = &small.admits.0;
    let head = heads.read("logs", 0).expect("read").expect("a head");
    assert_eq!(head.owner_node_id, None, "the head was given back");
    assert_eq!(head.term, 2, "the term it took is kept");
    assert!(
        head.writers.iter().any(|w| w == "node-1"),
        "the fenced writer stays named for the next taker: {:?}",
        head.writers
    );
    assert_eq!(
        registered_term(&c),
        1,
        "nothing was published by the refused open"
    );

    let roomy = node(&c, "node-2", 3, true, Some(takeover(&c, &one, &calls)));
    let budget = pool(1 << 30);
    roomy.role.set_shard_memory(&budget, true, 0);
    assert_eq!(
        seq(&write(&roomy.role, "d")),
        2,
        "after a (the commit) and b (the log)"
    );
    assert!(
        budget.in_use(Pool::WriterShards) > 0,
        "the restored commit is charged"
    );
}
