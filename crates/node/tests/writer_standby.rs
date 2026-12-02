//! docs/specs/placement-warm-move: a prepare restores the shard's published
//! commit into a standby, under a memory reservation, and an expired or
//! refused standby holds no memory.

#![allow(clippy::disallowed_methods)]

#[path = "hand_back_support/mod.rs"]
mod hand_back;

use hand_back::support::*;
use hand_back::*;
use oss_blob::{BlobStore, S3Op};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::writer::PREPARED_KEPT;

fn budget(open_indexes: usize) -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::OpenIndexes, open_indexes)
            .expect("fits"),
    )
}

/// node-1 holding index `a` (uuid `ua`) with a published commit, and node-2
/// holding nothing, its standbys charged to `budget`.
fn published(budget: &MemoryBudget) -> (Cluster, Node, Node) {
    let (c, one) = writing(&["a".to_owned()], false);
    let info = one.role.index_info("a").expect("index a");
    one.role.refresh(&info, 0).expect("publishes");
    let two = node(&c, "node-2", 1, false, None);
    two.role.set_standby_budget(budget);
    (c, one, two)
}

#[test]
fn a_prepare_restores_the_published_commit_into_a_standby_charged_to_open_indexes() {
    let pool = budget(64 << 20);
    let (c, _one, two) = published(&pool);
    let before: Vec<u64> = S3Op::ALL
        .iter()
        .map(|op| c.store.meter().count(*op))
        .collect();
    assert_eq!(two.role.prepare(("a", "ua"), 0, 1, 1).as_deref(), Ok("e2"));
    let (generation, bytes) = two.role.standby_of("ua", 0).expect("a standby");
    assert!(generation > 0, "read at the register's generation");
    assert!(bytes > 0);
    assert_eq!(pool.in_use(Pool::OpenIndexes), bytes);
    let spent: Vec<(S3Op, u64)> = S3Op::ALL
        .iter()
        .zip(before)
        .map(|(op, was)| (*op, c.store.meter().count(*op) - was))
        .filter(|(_, n)| *n > 0)
        .collect();
    assert!(
        spent
            .iter()
            .all(|(op, _)| format!("{op:?}").starts_with("Get")),
        "a standby only reads: {spent:?}"
    );
}

#[test]
fn an_expired_standby_returns_its_memory_on_the_timers_sweep() {
    let pool = budget(64 << 20);
    let (_c, _one, two) = published(&pool);
    two.role.set_prepared_millis(0);
    two.role.prepare(("a", "ua"), 0, 1, 1).expect("prepared");
    assert!(pool.in_use(Pool::OpenIndexes) > 0, "held until swept");
    two.role.drop_expired_prepares();
    assert_eq!(pool.in_use(Pool::OpenIndexes), 0);
    assert_eq!(two.role.standby_of("ua", 0), None);
}

#[test]
fn a_standby_with_no_room_in_the_pool_is_refused_and_holds_nothing() {
    let pool = budget(16);
    let (_c, _one, two) = published(&pool);
    let why = two.role.prepare(("a", "ua"), 0, 1, 1).expect_err("no room");
    assert!(why.contains("no memory"), "{why}");
    assert_eq!(pool.in_use(Pool::OpenIndexes), 0);
    assert_eq!(two.role.prepared("ua", 0), None);
}

#[test]
fn a_shard_with_no_published_commit_is_prepared_with_no_standby() {
    let pool = budget(64 << 20);
    let c = cluster();
    create(&c, "b", "ub");
    let two = node(&c, "node-2", 1, false, None);
    two.role.set_standby_budget(&pool);
    assert_eq!(two.role.prepare(("b", "ub"), 0, 1, 1).as_deref(), Ok("e2"));
    assert_eq!(two.role.prepared("ub", 0), Some((1, 1)));
    assert_eq!(two.role.standby_of("ub", 0), None);
}

#[test]
fn a_commit_that_cannot_be_read_is_prepared_with_no_standby_and_holds_nothing() {
    let pool = budget(64 << 20);
    let (c, _one, two) = published(&pool);
    c.store.fail_next(S3Op::Get, 64);
    let answer = two.role.prepare(("a", "ua"), 0, 1, 1);
    c.store.fail_next(S3Op::Get, 0);
    assert_eq!(answer.as_deref(), Ok("e2"), "not refused: the move goes on");
    assert_eq!(two.role.prepared("ua", 0), Some((1, 1)));
    assert_eq!(two.role.standby_of("ua", 0), None);
    assert_eq!(pool.in_use(Pool::OpenIndexes), 0);
}

#[test]
fn a_second_prepare_replaces_the_standby_and_its_reservation() {
    let pool = budget(64 << 20);
    let (_c, _one, two) = published(&pool);
    two.role.prepare(("a", "ua"), 0, 1, 1).expect("prepared");
    let (_, bytes) = two.role.standby_of("ua", 0).expect("a standby");
    two.role.prepare(("a", "ua"), 0, 1, 1).expect("again");
    assert_eq!(pool.in_use(Pool::OpenIndexes), bytes, "charged once");
}

#[test]
fn a_prepare_past_the_standby_cap_keeps_no_standby_but_is_remembered() {
    let pool = budget(256 << 20);
    let names: Vec<String> = (0..=PREPARED_KEPT).map(|i| format!("i{i}")).collect();
    let (c, one) = writing(&names, false);
    for name in &names {
        let info = one.role.index_info(name).expect("an index");
        one.role.refresh(&info, 0).expect("publishes");
    }
    let two = node(&c, "node-2", 1, false, None);
    two.role.set_standby_budget(&pool);
    for name in &names {
        let uuid = format!("u{name}");
        two.role.prepare((name, &uuid), 0, 1, 1).expect("prepared");
    }
    let held = names
        .iter()
        .filter(|n| two.role.standby_of(&format!("u{n}"), 0).is_some())
        .count();
    assert_eq!(held, PREPARED_KEPT);
    let last = format!("u{}", names.last().expect("a name"));
    assert_eq!(two.role.standby_of(&last, 0), None);
    assert_eq!(two.role.prepared(&last, 0), Some((1, 1)));
}
