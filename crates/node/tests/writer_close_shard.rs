//! A shard closed on purpose (a stock member whose copy the manager moved
//! away): published, let go of, and its head given back, so another node
//! takes it at once with every acknowledged write.

#[path = "proactive_support/mod.rs"]
mod support;

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_cluster::heads::shard_head_key;
use oss_format::ShardHead;
use oss_node::writer::Takeover;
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

#[test]
fn a_closed_shard_gives_its_head_back_and_another_node_takes_every_write() {
    let c = cluster();
    create(&c, "logs", "u1");
    let one = node(&c, "node-1", 1, false, Some(takeover_of(&c, "node-1", 1)));
    assert_eq!(seq(&write(&one.role, "a")), 0);
    assert_eq!(seq(&write(&one.role, "b")), 1);
    assert!(one.role.held("u1", 0));
    let term = head(&c).term;
    assert!(one.role.close_shard("u1", 0), "the head is given back");
    assert!(!one.role.held("u1", 0));
    let given = head(&c);
    assert_eq!(given.owner_node_id, None);
    assert_eq!(given.term, term);
    // node-1's lease is still live: node-2 takes the head only because it
    // was given back, and finds both writes.
    let two = node(&c, "node-2", 2, false, Some(takeover_of(&c, "node-2", 2)));
    assert_eq!(seq(&write(&two.role, "c")), 2);
    assert_eq!(head(&c).owner_node_id.as_deref(), Some("node-2"));
    // A shard not held is a no-op.
    assert!(!one.role.close_shard("u1", 0));
}
