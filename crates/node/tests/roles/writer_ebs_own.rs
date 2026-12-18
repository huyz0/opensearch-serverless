//! docs/specs/ebs-quorum-upkeep U3, own node (AC-6 at the role): a
//! restarted process covers its node's earlier process's quorum epochs. It
//! looks only once the same closed epoch stayed for the wait, takes the
//! shard the earlier process's head still names (replaying it), and once
//! that shard is published forgets the epoch, never its own live one.

use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};

use oss_blob::BlobStore;
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::{LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::writer::{DeadLogParts, DeadLogPass, DeadSnapshot, OwnCover};
use oss_writer::takeover::Predecessors;

use super::writer_ebs_takeover::{
    create_ebs, epochs_of, give_quorum_log, head_of, quorum, takeover,
};
use super::writer_takeover::{Cluster, Node, node_with, seq, write, write_to};

const TEN_MINUTES: i64 = 10 * 60 * 1000;

/// node-2's dead-log pass covering its own quorum log as process `e2`,
/// judging time by `now`.
fn pass_of(
    c: &Cluster,
    two: &Node,
    predecessors: &Arc<Predecessors>,
    now: &Arc<AtomicI64>,
) -> DeadLogPass {
    let store: Arc<dyn BlobStore> = c.store.clone();
    let membership = Arc::new(
        Membership::new(
            Arc::clone(&store),
            "",
            Arc::new(SystemClock),
            LeaseConfig {
                ttl_millis: 30_000,
                max_members: 16,
                conditional_deletes: false,
            },
        )
        .expect("membership"),
    );
    let heads = ShardHeadStore::new(
        Arc::clone(&store),
        "",
        Arc::new(SystemClock),
        30_000,
        Arc::new(LivenessOracle::new(Arc::clone(&membership))),
    )
    .expect("heads");
    let clock = Arc::clone(now);
    DeadLogPass::new(
        DeadLogParts {
            registers: Default::default(),
            membership,
            heads: Arc::new(heads),
            descriptors: Arc::clone(&c.descriptors),
            store,
            base: String::new(),
            node_id: "node-2".to_owned(),
            term: 2,
            budget: MemoryBudget::new(
                &BudgetConfig::new(256 << 20)
                    .with_pool(Pool::RequestBodies, 64 << 20)
                    .expect("pool"),
            ),
            buffer_bytes: 1 << 16,
            first_wait_millis: 1,
            predecessors: Some(Arc::clone(predecessors)),
        },
        Box::new(move || clock.load(Ordering::SeqCst)),
    )
    .with_own(OwnCover::new(
        Arc::clone(&two.role),
        Arc::clone(predecessors),
        "node-2",
        "e2",
    ))
}

#[test]
fn a_restarted_process_takes_and_forgets_its_earlier_processs_epoch() {
    let c = super::writer_takeover::cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    create_ebs(&c, "other", "u2");
    // node-2's earlier process logs `a` and `b`, publishes neither, and is gone.
    let old = node_with(&c, "node-2@old", 1, false, None, None);
    give_quorum_log(&c, &q, "node-2", &old, None);
    assert_eq!(seq(&write(&old.role, "a")), 0);
    assert_eq!(seq(&write(&old.role, "b")), 1);
    drop(old);
    // This process writes another shard: its open closes epoch 1.
    let (taking, predecessors) = takeover(&c);
    let two = node_with(&c, "node-2", 2, false, Some(taking), None);
    give_quorum_log(&c, &q, "node-2", &two, Some(&predecessors));
    assert_eq!(seq(&write_to(&two.role, "other", "x")), 0);
    assert_eq!(epochs_of(&q, "node-2"), ["1:Closed(Some(1))", "2:Open"]);

    let now = Arc::new(AtomicI64::new(1_000_000));
    let pass = pass_of(&c, &two, &predecessors, &now);
    let nobody_dead = || DeadSnapshot {
        live: Arc::from(Vec::new()),
        dead: Vec::new(),
    };
    let advance = |millis: i64| now.fetch_add(millis, Ordering::SeqCst);

    // Seen, but not yet waited for: no try.
    assert_eq!(pass.run(&nobody_dead(), false).own, None);
    advance(TEN_MINUTES - 1);
    assert_eq!(pass.run(&nobody_dead(), false).own, None);
    assert_eq!(head_of(&c).owner_ephemeral_id.as_deref(), Some("old"));

    // The epoch stayed: the shard the earlier process still holds is taken.
    advance(1);
    let first = pass.run(&nobody_dead(), false).own.expect("a try");
    assert_eq!(
        (first.taken, first.published, first.forgotten),
        (1, false, false),
        "{first:?}"
    );
    assert_eq!(head_of(&c).owner_ephemeral_id.as_deref(), Some("e2"));
    assert_eq!(epochs_of(&q, "node-2"), ["1:Closed(Some(1))", "2:Open"]);

    // Published by the take: the next try forgets epoch 1; the live epoch stays.
    advance(TEN_MINUTES);
    let second = pass.run(&nobody_dead(), false).own.expect("a try");
    assert!(second.published && second.forgotten, "{second:?}");
    assert_eq!(epochs_of(&q, "node-2"), ["2:Open"]);

    // Nothing settling: no more tries, and the process writes on.
    advance(TEN_MINUTES * 100);
    assert_eq!(pass.run(&nobody_dead(), false).own, None);
    assert_eq!(seq(&write(&two.role, "c")), 2, "after a and b");
    assert_eq!(seq(&write_to(&two.role, "other", "y")), 1);
}

#[test]
fn a_process_a_newer_one_replaced_seals_and_takes_nothing() {
    let c = super::writer_takeover::cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    create_ebs(&c, "other", "u2");
    create_ebs(&c, "third", "u3");
    let old = node_with(&c, "node-2@old", 1, false, None, None);
    give_quorum_log(&c, &q, "node-2", &old, None);
    assert_eq!(seq(&write(&old.role, "a")), 0);
    drop(old);
    let (taking, predecessors) = takeover(&c);
    let two = node_with(&c, "node-2", 2, false, Some(taking), None);
    give_quorum_log(&c, &q, "node-2", &two, Some(&predecessors));
    assert_eq!(seq(&write_to(&two.role, "other", "x")), 0);
    // A newer process of node-2 starts and writes while e2 still runs.
    let new = node_with(&c, "node-2@new", 3, false, None, None);
    give_quorum_log(&c, &q, "node-2", &new, None);
    assert_eq!(seq(&write_to(&new.role, "third", "z")), 0);
    let before = epochs_of(&q, "node-2");
    assert_eq!(before.last().map(String::as_str), Some("3:Open"));

    let now = Arc::new(AtomicI64::new(1_000_000));
    let pass = pass_of(&c, &two, &predecessors, &now);
    let nobody_dead = || DeadSnapshot {
        live: Arc::from(Vec::new()),
        dead: Vec::new(),
    };
    assert_eq!(pass.run(&nobody_dead(), false).own, None);
    now.fetch_add(TEN_MINUTES, Ordering::SeqCst);
    let tried = pass.run(&nobody_dead(), false).own.expect("a try");
    assert!(tried.failed.is_some() && tried.taken == 0, "{tried:?}");
    assert_eq!(
        epochs_of(&q, "node-2"),
        before,
        "the newer epoch stays open"
    );
    assert_eq!(head_of(&c).owner_ephemeral_id.as_deref(), Some("old"));
    // e2's log ended: it looks no more.
    now.fetch_add(TEN_MINUTES * 100, Ordering::SeqCst);
    assert_eq!(pass.run(&nobody_dead(), false).own, None);
}
