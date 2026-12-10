//! A node whose lease was revoked lets go of every shard it holds, and the
//! next request reopens the shard from its log.

#[path = "proactive_support/mod.rs"]
mod support;

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_node::writer::Takeover;
use oss_writer::bulk::ItemResult;
use support::*;

fn writer() -> (Cluster, Node) {
    let c = cluster();
    create(&c, "logs", "u1");
    let store: Arc<dyn BlobStore> = c.store.clone();
    let one = node(
        &c,
        "node-1",
        1,
        false,
        Some(Takeover::from_leases(store, "", "node-1", 1, 1 << 20)),
    );
    assert_eq!(seq(&write(&one.role, "a")), 0);
    (c, one)
}

#[test]
fn release_all_lets_go_of_every_held_shard_and_the_next_write_reopens_it() {
    let (_c, one) = writer();
    assert!(one.role.held("u1", 0));
    assert_eq!(one.role.release_all(), 1);
    assert!(!one.role.held("u1", 0));
    assert_eq!(one.role.release_all(), 0, "nothing left to release");
    // The log is durable: the shard reopens and the sequence continues.
    // The reopen may end the epoch the log window was in once more, as
    // after any released shard: a client's retry lands.
    let landed = (0..3).find_map(|_| match write(&one.role, "b") {
        ItemResult::Written { written, .. } => Some(written.seq_no),
        _ => None,
    });
    assert_eq!(landed, Some(1));
    assert!(one.role.held("u1", 0));
}

#[test]
fn a_read_after_release_all_is_served_from_the_reopened_shard() {
    let (_c, one) = writer();
    one.role.release_all();
    let got = one.role.get(&info(), 0, "a", true).expect("reads");
    assert!(got.is_some(), "the acknowledged write is still there");
}
