//! docs/specs/placement-warm-move: a shard handed to this node is opened
//! from one head read and no swap, from its standby when the commit builds
//! on it, and otherwise from the whole commit; a head this node did not get
//! by a hand-over is taken as before.

#![allow(clippy::disallowed_methods)]
// ARITH: test arithmetic on terms and counts; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "hand_back_support/mod.rs"]
mod hand_back;

use std::sync::Arc;

use hand_back::support::*;
use hand_back::*;
use oss_blob::{BlobStore, S3Op};
use oss_cluster::heads::{ShardHeadStore, shard_head_key};
use oss_cluster::{LeaseClock, LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_format::{CommitManifest, ShardHead, ShardRef};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_writer::bulk::{IndexInfo, ItemResult};

const AT: ShardRef<'static> = ShardRef {
    index: "a",
    uuid: "ua",
    shard: 0,
};

fn budget() -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::OpenIndexes, 64 << 20)
            .expect("fits"),
    )
}

fn heads(c: &Cluster) -> ShardHeadStore {
    let clock: Arc<dyn LeaseClock> = Arc::new(SystemClock);
    let config = LeaseConfig {
        ttl_millis: 30_000,
        max_members: 16,
        conditional_deletes: false,
    };
    let membership = Arc::new(Membership::new(c.io(), "", Arc::clone(&clock), config).expect("m"));
    ShardHeadStore::new(
        c.io(),
        "",
        clock,
        30_000,
        Arc::new(LivenessOracle::new(membership)),
    )
    .expect("heads")
}

fn head(c: &Cluster) -> (ShardHead, u64) {
    let mut buf = vec![0u8; 1 << 16];
    let read = c
        .store
        .read_register(&shard_head_key("", "a", 0), &mut buf)
        .expect("reads")
        .expect("a head");
    (
        ShardHead::parse(&buf[..read.len]).expect("parses"),
        read.generation,
    )
}

/// The commit register's manifest term and generation.
fn register(c: &Cluster) -> (u64, u64) {
    let mut buf = vec![0u8; 1 << 20];
    let read = c
        .store
        .read_register(&AT.manifest_key("").expect("key"), &mut buf)
        .expect("reads")
        .expect("a commit");
    let term = CommitManifest::parse(&buf[..read.len])
        .expect("parses")
        .term;
    (term, read.generation)
}

fn plant(c: &Cluster, head: &ShardHead) {
    let (_, generation) = self::head(c);
    c.store
        .swap_register(
            &shard_head_key("", "a", 0),
            generation,
            &head.to_bytes().expect("bytes"),
        )
        .expect("swaps");
}

fn counts(c: &Cluster) -> Vec<u64> {
    S3Op::ALL
        .iter()
        .map(|op| c.store.meter().count(*op))
        .collect()
}

fn spent(c: &Cluster, before: &[u64], op: S3Op) -> u64 {
    let at = S3Op::ALL.iter().position(|o| *o == op).expect("an op");
    c.store.meter().count(op) - before[at]
}

/// node-1 holding index `a` with doc `1` published; node-2 holding nothing,
/// its standbys charged to `pool` when given one.
fn rig(pool: Option<&MemoryBudget>) -> (Cluster, Node, Node, IndexInfo) {
    let (c, one) = writing(&["a".to_owned()], false);
    let info = one.role.index_info("a").expect("index a");
    one.role.refresh(&info, 0).expect("publishes");
    let two = node(&c, "node-2", 1, false, None);
    if let Some(pool) = pool {
        two.role.set_standby_budget(pool);
    }
    (c, one, two, info)
}

fn found(node: &Node, info: &IndexInfo, id: &str) -> bool {
    node.role.get(info, 0, id, true).expect("reads").is_some()
}

/// node-1 hands the head it holds at `term` to node-2.
fn hand(c: &Cluster, term: i64) -> ShardHead {
    heads(c)
        .transfer("a", 0, ("node-1", "e1"), term, "ua", ("node-2", "e2"))
        .expect("transfers")
        .expect("handed")
}

#[test]
fn a_handed_over_shard_opens_from_its_standby_with_no_swap_and_fetches_only_the_delta() {
    let pool = budget();
    let (c, one, two, info) = rig(Some(&pool));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    let held = pool.in_use(Pool::OpenIndexes);
    assert!(held > 0);
    // Acknowledged after the prepare, published by the holder before it hands over.
    assert!(matches!(
        write_in(&one.role, "a", "2"),
        ItemResult::Written { .. }
    ));
    one.role.refresh(&info, 0).expect("the delta publish");
    let handed = hand(&c, term);
    let (_, head_generation) = head(&c);

    let before = counts(&c);
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (1, 0), "from the standby");
    assert_eq!(head(&c), (handed, head_generation), "no swap");
    assert_eq!(spent(&c, &before, S3Op::Put), 0);
    assert_eq!(spent(&c, &before, S3Op::List), 0);
    assert_eq!(pool.in_use(Pool::OpenIndexes), 0, "the standby is spent");
    assert!(found(&two, &info, "1") && found(&two, &info, "2"));

    // Its first publish swaps over the adopted generation, at its own term.
    assert!(matches!(
        write_in(&two.role, "a", "3"),
        ItemResult::Written { .. }
    ));
    two.role.refresh(&info, 0).expect("publishes");
    assert_eq!(register(&c).0, u64::try_from(term + 1).expect("t"));
}

#[test]
fn the_first_publish_after_a_hand_over_fails_when_the_register_moved_rather_than_overwrite_it() {
    let pool = budget();
    let (c, one, two, info) = rig(Some(&pool));
    let (term, generation) = (head(&c).0.term, register(&c).1);
    two.role
        .prepare(("a", "ua"), 0, term, i64::try_from(generation).expect("g"))
        .expect("prepared");
    hand(&c, term);
    two.role.hold(&info, 0).expect("opens");
    // A holder that publishes after its hand-over breaks the move's order.
    assert!(matches!(
        write_in(&one.role, "a", "late"),
        ItemResult::Written { .. }
    ));
    one.role
        .refresh(&info, 0)
        .expect("the holder's late publish");
    let moved = register(&c);
    assert!(matches!(
        write_in(&two.role, "a", "3"),
        ItemResult::Written { .. }
    ));
    assert!(two.role.refresh(&info, 0).is_err(), "the adoption is lost");
    assert_eq!(register(&c), moved, "the register is left as it was");
}

#[test]
fn a_handed_over_shard_with_no_standby_opens_from_the_whole_commit_with_no_swap() {
    let (c, _one, two, info) = rig(None);
    let term = head(&c).0.term;
    two.role.prepare(("a", "ua"), 0, term, 1).expect("prepared");
    let handed = hand(&c, term);
    let generation = head(&c).1;
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (0, 1));
    assert_eq!(head(&c), (handed, generation), "no swap, no new term");
    assert!(found(&two, &info, "1"));
}

#[test]
fn a_head_at_another_term_than_the_prepared_one_drops_the_standby_and_opens_cold() {
    let pool = budget();
    let (c, _one, two, info) = rig(Some(&pool));
    let term = head(&c).0.term;
    two.role
        .prepare(("a", "ua"), 0, term + 5, 1)
        .expect("prepared");
    let handed = hand(&c, term);
    two.role.hold(&info, 0).expect("opens");
    assert_eq!(two.role.transfer_opens(), (0, 1));
    assert_eq!(head(&c).0, handed);
    assert_eq!(pool.in_use(Pool::OpenIndexes), 0, "dropped");
    assert!(found(&two, &info, "1"));
}

#[test]
fn a_head_naming_writers_or_another_incarnation_is_taken_as_before() {
    for (writers, uuid) in [
        (vec!["node-1".to_owned()], "ua"),
        (Vec::new(), "an-older-ua"),
    ] {
        let pool = budget();
        let (c, _one, two, info) = rig(Some(&pool));
        let (current, _) = head(&c);
        two.role
            .prepare(("a", "ua"), 0, current.term, 1)
            .expect("prepared");
        plant(
            &c,
            &ShardHead {
                term: current.term + 1,
                owner_node_id: Some("node-2".into()),
                owner_ephemeral_id: Some("e2".into()),
                index_uuid: Some(uuid.into()),
                writers: writers.clone(),
                ..current.clone()
            },
        );
        let _ = two.role.hold(&info, 0);
        assert_eq!(two.role.transfer_opens(), (0, 0), "{writers:?} {uuid}");
        assert!(head(&c).0.term > current.term + 1, "taken by a swap");
    }
}

#[test]
fn a_prepared_shard_not_yet_handed_over_is_refused_and_keeps_its_standby() {
    let pool = budget();
    let (c, _one, two, info) = rig(Some(&pool));
    let term = head(&c).0.term;
    two.role.prepare(("a", "ua"), 0, term, 1).expect("prepared");
    let err = two.role.hold(&info, 0).expect_err("held by node-1");
    assert_eq!(err.holder.as_deref(), Some("node-1"));
    assert!(two.role.standby_of("ua", 0).is_some());
    assert_eq!(two.role.transfer_opens(), (0, 0));
}
