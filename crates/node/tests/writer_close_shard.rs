//! A shard closed on purpose (a stock member whose copy the manager moved
//! away): published in full, let go of, and its head given back, so another
//! node takes it at once with every acknowledged write; kept held when that
//! cannot be done.

// ARITH: test arithmetic on counts and times; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "proactive_support/mod.rs"]
mod support;

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oss_blob::{BlobStore, S3Op};
use oss_cluster::heads::shard_head_key;
use oss_format::ShardHead;
use oss_node::writer::{Closed, DescriptorIncarnation, Incarnation, PackConfig, Takeover};
use support::*;

fn head(c: &Cluster) -> ShardHead {
    let mut buf = vec![0u8; 1 << 16];
    let read = c
        .store
        .read_register(&shard_head_key("", "logs", 0), &mut buf)
        .expect("reads")
        .expect("a head");
    ShardHead::parse(&buf[..read.len]).expect("parses")
}

fn takeover_of(c: &Cluster, id: &str, term: i64) -> Takeover {
    let store: Arc<dyn BlobStore> = c.store.clone();
    Takeover::from_leases(
        &oss_node::meta_registers::MetaRegisters::default(),
        store,
        "",
        id,
        term,
        1 << 20,
    )
}

fn counts(c: &Cluster) -> [u64; 4] {
    [S3Op::Get, S3Op::Put, S3Op::List, S3Op::Delete].map(|op| c.store.meter().count(op))
}

/// node-1 wrote `a` and `b`, held only by its log.
fn written() -> (Cluster, Node) {
    let c = cluster();
    create(&c, "logs", "u1");
    let one = node(&c, "node-1", 1, false, Some(takeover_of(&c, "node-1", 1)));
    assert_eq!(seq(&write(&one.role, "a")), 0);
    assert_eq!(seq(&write(&one.role, "b")), 1);
    (c, one)
}

/// A second node, node-1's lease still live, continues after both writes:
/// only a given-back head lets it take the shard, and only a register
/// holding both writes gives it the next sequence number.
fn taken_by_another(c: &Cluster) {
    let two = node(c, "node-2", 2, false, Some(takeover_of(c, "node-2", 2)));
    assert_eq!(seq(&write(&two.role, "c")), 2);
    assert_eq!(head(c).owner_node_id.as_deref(), Some("node-2"));
}

#[test]
fn a_closed_shard_gives_its_head_back_and_another_node_takes_every_write() {
    let (c, one) = written();
    assert!(one.role.held("u1", 0));
    let term = head(&c).term;
    let before = counts(&c);
    assert_eq!(one.role.close_shard("u1", 0), Closed::GivenBack);
    let after = counts(&c);
    // No listing, and no delete; the publish and the head's give-back are
    // the only requests.
    assert_eq!(after[2], before[2], "no LIST");
    assert_eq!(after[3], before[3], "no DELETE");
    assert!(!one.role.held("u1", 0));
    let given = head(&c);
    assert_eq!(given.owner_node_id, None);
    assert_eq!(given.term, term);
    taken_by_another(&c);
    assert_eq!(one.role.close_shard("u1", 0), Closed::NotHeld);
}

#[test]
fn a_publish_that_fails_keeps_the_shard_held_and_a_later_close_gives_it_back() {
    let (c, one) = written();
    c.store.fail_next(S3Op::Put, 1_000);
    let kept = one.role.close_shard("u1", 0);
    assert!(matches!(kept, Closed::Kept(_)), "{kept:?}");
    assert!(one.role.held("u1", 0), "still held");
    assert_eq!(head(&c).owner_node_id.as_deref(), Some("node-1"));
    c.store.fail_next(S3Op::Put, 0);
    assert_eq!(one.role.close_shard("u1", 0), Closed::GivenBack);
    taken_by_another(&c);
}

#[test]
fn a_shard_asleep_here_has_its_head_given_back() {
    let (c, one) = written();
    let now = u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("after 1970")
            .as_millis(),
    )
    .expect("fits");
    assert_eq!(one.role.hibernate_idle(1, now + 10_000).hibernated, 1);
    assert_eq!(head(&c).owner_node_id.as_deref(), Some("node-1"));
    assert_eq!(one.role.close_shard("u1", 0), Closed::GivenBack);
    assert_eq!(head(&c).owner_node_id, None);
    taken_by_another(&c);
}

#[test]
fn a_packed_shard_is_published_to_its_register_before_its_head_is_given_back() {
    let c = cluster();
    create(&c, "logs", "u1");
    let incarnation: (Arc<dyn Incarnation>, Duration) = (
        Arc::new(DescriptorIncarnation::new(Arc::clone(&c.descriptors))),
        Duration::from_secs(600),
    );
    let packs = PackConfig {
        max_blob_bytes: 8 << 20,
        linger: Duration::from_millis(1),
        publish_threads: 2,
        collect: false,
    };
    let one = node_with_packs(
        &c,
        "node-1",
        1,
        false,
        Some(takeover_of(&c, "node-1", 1)),
        |routes| Arc::new(routes),
        incarnation,
        Some(packs),
    );
    assert_eq!(seq(&write(&one.role, "a")), 0);
    assert_eq!(seq(&write(&one.role, "b")), 1);
    assert_eq!(one.role.close_shard("u1", 0), Closed::GivenBack);
    taken_by_another(&c);
}
