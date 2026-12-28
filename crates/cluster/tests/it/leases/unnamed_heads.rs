//! A head taken without naming a writer (docs/specs/ebs-quorum-writer):
//! a process re-takes its own head only while it logged nothing under it.

use std::sync::Arc;

use oss_blob::{BlobStore, S3Op};
use oss_cluster::heads::{Acquisition, ShardHeadStore};
use oss_cluster::{LeaseClock, LivenessOracle};

use crate::leases::{BASE, Fleet, TTL, lease};

fn heads(fleet: &Fleet) -> ShardHeadStore {
    let store: Arc<dyn BlobStore> = fleet.store.clone();
    let clock: Arc<dyn LeaseClock> = fleet.clock.clone();
    let oracle = Arc::new(LivenessOracle::new(Arc::new(fleet.node())));
    ShardHeadStore::new(store, BASE, clock, TTL, oracle).unwrap()
}

#[test]
fn a_process_whose_log_is_empty_retakes_its_own_head_unnamed() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    let Some(Acquisition::Won { head, .. }) = heads
        .acquire_unnamed("logs", 0, ("n1", "en1"), Some("u1"), false)
        .unwrap()
    else {
        panic!("won");
    };
    assert_eq!(head.term, 1);
    let before = fleet.total();
    let Some(Acquisition::Won { head, taken_from }) = heads
        .acquire_unnamed("logs", 0, ("n1", "en1"), Some("u1"), true)
        .unwrap()
    else {
        panic!("re-taken");
    };
    assert_eq!(head.term, 2);
    assert!(head.owned_by("n1", "en1"));
    assert!(head.writers.is_empty(), "nobody named: {:?}", head.writers);
    assert_eq!(taken_from.as_deref(), Some("n1"));
    assert_eq!(
        fleet.total().saturating_sub(before),
        2,
        "the head read and its swap, no lease read or revoke"
    );
    assert_eq!(fleet.count(S3Op::List), 0);
}

#[test]
fn an_own_head_is_declined_unless_the_process_logged_nothing() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads
        .acquire_unnamed("logs", 0, ("n1", "en1"), Some("u1"), false)
        .unwrap();
    let (before, total) = (fleet.count(S3Op::Put), fleet.total());
    assert!(matches!(
        heads.acquire_unnamed("logs", 0, ("n1", "en1"), Some("u1"), false),
        Ok(None)
    ));
    // Same node id, another process: the log it has is not the owner's.
    assert!(matches!(
        heads.acquire_unnamed("logs", 0, ("n1", "en2"), Some("u1"), true),
        Ok(None)
    ));
    assert_eq!(fleet.count(S3Op::Put), before, "a decline writes nothing");
    assert_eq!(fleet.total().saturating_sub(total), 2, "one head read each");
    assert_eq!(heads.read("logs", 0).unwrap().unwrap().term, 1);
}

#[test]
fn a_head_naming_writers_is_never_retaken_unnamed() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    // n1's next process takes over by name: n1 is now a writer to replay.
    heads.acquire("logs", 0, "n1", "en2", Some("u1")).unwrap();
    let head = heads.read("logs", 0).unwrap().unwrap();
    assert!(head.owned_by("n1", "en2"));
    assert_eq!(head.writers, ["n1"]);
    assert!(matches!(
        heads.acquire_unnamed("logs", 0, ("n1", "en2"), Some("u1"), true),
        Ok(None)
    ));
    assert_eq!(heads.read("logs", 0).unwrap().unwrap(), head);
}

#[test]
fn an_unnamed_take_declines_a_revoked_owners_head_for_the_named_take() {
    let fleet = Fleet::new();
    let owner = lease("n1");
    fleet.node().renew(&owner).unwrap();
    let heads = heads(&fleet);
    heads
        .acquire_unnamed("logs", 0, ("n1", "en1"), Some("u1"), false)
        .unwrap();
    assert!(matches!(
        heads.acquire_unnamed("logs", 0, ("n2", "en2"), Some("u1"), false),
        Ok(Some(Acquisition::HeldByAnother(_)))
    ));
    // A verdict revokes the owner's lease before its claim runs out: the
    // unnamed take declines, so the named take replays the owner's log.
    fleet.node().revoke_dead("n1", &owner.ephemeral_id);
    fleet.clock.advance(1_001);
    let puts = fleet.count(S3Op::Put);
    assert!(matches!(
        heads.acquire_unnamed("logs", 0, ("n2", "en2"), Some("u1"), false),
        Ok(None)
    ));
    assert_eq!(fleet.count(S3Op::Put), puts, "a decline writes nothing");
    let Some(Acquisition::Won { head, taken_from }) = heads
        .acquire("logs", 0, "n2", "en2", Some("u1"))
        .map(Some)
        .unwrap()
    else {
        panic!("taken by name");
    };
    assert_eq!(taken_from.as_deref(), Some("n1"));
    assert_eq!(head.writers, ["n1"]);
}
