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
        Some(Takeover::from_leases(
            &oss_node::meta_registers::MetaRegisters::default(),
            store,
            "",
            "node-1",
            1,
            1 << 20,
        )),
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

#[test]
fn a_node_whose_lease_ran_out_refuses_reads_and_writes_until_it_stands_again() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let (_c, one) = writer();
    let standing = Arc::new(AtomicBool::new(true));
    let seen = Arc::clone(&standing);
    assert!(
        one.role
            .set_lease_standing(Arc::new(move || seen.load(Ordering::SeqCst)))
    );
    assert!(
        one.role
            .get(&info(), 0, "a", true)
            .expect("reads")
            .is_some()
    );
    standing.store(false, Ordering::SeqCst);
    let refused = write(&one.role, "b");
    assert!(
        matches!(refused, ItemResult::Failed { status: 503, .. }),
        "{refused:?}"
    );
    assert!(
        one.role.get(&info(), 0, "a", true).is_err(),
        "no stale read"
    );
    standing.store(true, Ordering::SeqCst);
    assert!(
        one.role
            .get(&info(), 0, "a", true)
            .expect("reads")
            .is_some()
    );
}

#[test]
fn a_publish_racing_the_release_neither_panics_nor_wedges_the_shard() {
    let (_c, one) = writer();
    let role = Arc::clone(&one.role);
    for round in 0..20 {
        let id = format!("r{round}");
        let racing = Arc::clone(&role);
        let publish = std::thread::spawn(move || {
            let _ = racing.refresh(&info(), 0);
        });
        role.release_all();
        publish.join().expect("the publish does not panic");
        // The shard takes writes again: a client's retry lands.
        let landed = (0..4).any(|_| matches!(write(&one.role, &id), ItemResult::Written { .. }));
        assert!(
            landed,
            "round {round}: the shard takes writes after the race"
        );
    }
}

/// Found by the racing test: a write acknowledged after the first reopen
/// (which fences the node's own epoch, so the log rolls to the next) was not
/// replayed by the next reopen and its sequence number was reused: the node's
/// own log was read once, by its epochs then, and kept. It also happened after
/// a failed put, so it was not the release this change adds.
#[test]
fn a_write_acknowledged_after_an_epoch_roll_survives_the_next_reopen() {
    let (_c, one) = writer();
    one.role.release_all();
    // The reopen fenced the epoch: this write may need one retry.
    let landed =
        (0..4).any(|_| matches!(write(&one.role, "after-roll"), ItemResult::Written { .. }));
    assert!(landed);
    one.role.release_all();
    let got = (0..4).find_map(|_| one.role.get(&info(), 0, "after-roll", true).ok());
    assert!(
        got.is_some_and(|g| g.is_some()),
        "the acknowledged write is still there"
    );
}

#[test]
fn a_write_acknowledged_after_a_failed_put_survives_the_next_failed_put() {
    use oss_blob::S3Op;
    let (c, one) = writer();
    for round in 0..4 {
        let id = format!("q{round}");
        let landed = (0..4).any(|_| matches!(write(&one.role, &id), ItemResult::Written { .. }));
        assert!(landed, "{id} wrote");
        // A failed put releases the shard like any failed write.
        c.store.fail_next(S3Op::Put, 1);
        let _ = write(&one.role, "doomed");
        let got = (0..4).find_map(|_| one.role.get(&info(), 0, &id, true).ok());
        assert!(got.is_some_and(|g| g.is_some()), "{id} is still there");
    }
}
