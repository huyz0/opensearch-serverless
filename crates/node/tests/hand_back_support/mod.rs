//! Helpers the placement hand-back tests share: members, placement, and a
//! node writing a set of indexes.

#![allow(dead_code)]

#[path = "../proactive_support/mod.rs"]
pub mod support;

use std::sync::Arc;

use oss_blob::{BlobStore, S3Op};
use oss_cluster::heads::shard_head_key;
use oss_cluster::placement::{ShardKey, owner};
use oss_format::{NodeLease, ShardHead};
use oss_node::writer::Takeover;
use oss_writer::bulk::ItemResult;
use support::*;

pub fn requests(c: &Cluster) -> u64 {
    S3Op::ALL
        .into_iter()
        .map(|op| c.store.meter().count(op))
        .sum()
}

/// A live ingest member holding `held` of `cap`.
pub fn member(id: &str, held: i32, cap: i32) -> NodeLease {
    let mut lease = NodeLease::new(id, "e", "addr", i64::MAX);
    lease.set_roles(["ingest".to_owned()]);
    lease.held = held;
    lease.cap = cap;
    lease
}

pub fn fleet(others: &[NodeLease]) -> Vec<NodeLease> {
    let mut all = vec![member("node-1", 0, 0)];
    all.extend_from_slice(others);
    all
}

/// Index names whose shard 0 placement over node-1 and node-2 gives to
/// `to`, `n` of them.
pub fn placed_on(to: &str, n: usize) -> Vec<String> {
    (0..)
        .map(|i| format!("ix{i}"))
        .filter(|name| owner(ShardKey::new(name, 0), ["node-1", "node-2"]) == Some(to))
        .take(n)
        .collect()
}

/// node-1 over indexes `names`, each written once.
pub fn writing(names: &[String], on: bool) -> (Cluster, Node) {
    let c = cluster();
    for name in names {
        create(&c, name, &format!("u{name}"));
    }
    let store: Arc<dyn BlobStore> = c.store.clone();
    let one = node(
        &c,
        "node-1",
        1,
        false,
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            store,
            "",
            "node-1",
            1,
            1 << 20,
        )),
    );
    one.role.set_hand_back(on);
    for name in names {
        assert!(matches!(
            write_in(&one.role, name, "1"),
            ItemResult::Written { .. }
        ));
    }
    (c, one)
}

pub fn head_owner(c: &Cluster, index: &str) -> Option<String> {
    let mut buf = vec![0u8; 1 << 16];
    let read = c
        .store
        .read_register(&shard_head_key("", index, 0), &mut buf)
        .expect("reads")
        .expect("a head");
    ShardHead::parse(&buf[..read.len])
        .expect("parses")
        .owner_node_id
}
