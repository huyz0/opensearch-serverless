//! Shard heads (docs/specs/shard-head/SPEC.md, AC-3 to AC-7).

use std::sync::Arc;

use oss_blob::{BlobStore, S3Op};
use oss_cluster::heads::{Acquisition, ShardHeadStore, shard_head_key};
use oss_cluster::{LeaseClock, LivenessOracle};

use crate::leases::{BASE, Fleet, TTL, lease};

fn heads(fleet: &Fleet) -> ShardHeadStore {
    let store: Arc<dyn BlobStore> = fleet.store.clone();
    let clock: Arc<dyn LeaseClock> = fleet.clock.clone();
    let oracle = Arc::new(LivenessOracle::new(Arc::new(fleet.node())));
    ShardHeadStore::new(store, BASE, clock, TTL, oracle).unwrap()
}

#[test]
fn a_key_is_the_javas_shard_head_blob() {
    // From `RegisterMap.shardHeadBlob` over `Murmur3HashFunction`.
    for (index, shard, name) in [
        ("logs", 0, "00-logs#0"),
        ("logs", 3, "70-logs#3"),
        ("a", 12, "5b-a#12"),
        ("my-index", 7, "d2-my-index#7"),
    ] {
        assert_eq!(
            shard_head_key("", index, shard),
            format!("shards/{name}"),
            "{index}[{shard}]"
        );
    }
    assert_eq!(shard_head_key("d/", "logs", 3), "d/shards/70-logs#3");
}

#[test]
fn a_read_is_one_get_and_an_absent_head_is_none() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    let before = fleet.total();
    assert_eq!(heads.read("logs", 0).unwrap(), None);
    assert_eq!(fleet.total() - before, 1);
    heads.acquire("logs", 0, "n1", "en1", None).unwrap();
    let before = fleet.total();
    let head = heads.read("logs", 0).unwrap().unwrap();
    assert_eq!(fleet.total() - before, 1);
    assert!(head.owned_by("n1", "en1"));
    assert_eq!(fleet.count(S3Op::List), 0);
}

#[test]
fn an_absent_head_is_created_at_term_one_with_one_create() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    let before = fleet.total();
    let Acquisition::Won { head, taken_from } =
        heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap()
    else {
        panic!("won");
    };
    assert_eq!((head.term, taken_from), (1, None));
    assert_eq!(head.index_uuid.as_deref(), Some("u1"));
    assert_eq!(head.lease_expires_at_millis, fleet.clock.now() + TTL);
    assert_eq!(fleet.total() - before, 2, "a read and a create");
}

#[test]
fn a_live_owner_keeps_the_shard_and_nothing_is_written() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", None).unwrap();
    // Past the head's own stamp, so the lease decides: n1's is live.
    fleet.clock.advance(TTL - 1);
    fleet.node().renew(&lease("n1")).unwrap();
    fleet.clock.advance(2);
    let (puts, gets) = (fleet.count(S3Op::Put), fleet.count(S3Op::Get));
    let Acquisition::HeldByAnother(head) = heads.acquire("logs", 0, "n2", "en2", None).unwrap()
    else {
        panic!("refused");
    };
    assert!(head.owned_by("n1", "en1"));
    assert_eq!(fleet.count(S3Op::Put), puts, "no write");
    let spent = fleet.count(S3Op::Get) - gets;
    // The head and the owner's lease; only an unowned head is read again.
    assert_eq!(spent, 2, "reads");
}

#[test]
fn a_gone_owners_shard_is_taken_at_the_next_term_naming_it_a_writer() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", None).unwrap();
    fleet.clock.advance(TTL * 2);
    let Acquisition::Won { head, taken_from } =
        heads.acquire("logs", 0, "n2", "en2", None).unwrap()
    else {
        panic!("won");
    };
    assert_eq!(head.term, 2);
    assert_eq!(taken_from.as_deref(), Some("n1"));
    assert_eq!(head.writers, ["n1"]);
    assert!(
        fleet.lease("n1").unwrap().revoked,
        "its lease was revoked first"
    );
}

#[test]
fn another_incarnation_is_taken_without_its_writers() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", Some("old")).unwrap();
    let Acquisition::Won { head, taken_from } =
        heads.acquire("logs", 0, "n2", "en2", Some("new")).unwrap()
    else {
        panic!("won");
    };
    assert_eq!((head.term, taken_from), (2, None));
    assert!(head.writers.is_empty());
    assert_eq!(head.index_uuid.as_deref(), Some("new"));
}

#[test]
fn one_of_two_racing_nodes_wins_an_absent_head() {
    let fleet = Fleet::new();
    let heads = Arc::new(heads(&fleet));
    let threads: Vec<_> = ["n1", "n2"]
        .into_iter()
        .map(|n| {
            let heads = Arc::clone(&heads);
            std::thread::spawn(move || heads.acquire("logs", 0, n, "e", None).unwrap())
        })
        .collect();
    let won = threads
        .into_iter()
        .map(|t| t.join().unwrap())
        .filter(|a| matches!(a, Acquisition::Won { .. }))
        .count();
    assert_eq!(won, 1);
}

#[test]
fn a_release_clears_the_owner_and_keeps_the_term_and_writers() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    let before = fleet.total();
    assert!(heads.release("logs", 0, "n1", "en1", 1, "u1").unwrap());
    assert_eq!(fleet.total() - before, 2, "one read and one swap");
    let head = heads.read("logs", 0).unwrap().unwrap();
    assert_eq!(head.owner_node_id, None);
    assert_eq!((head.term, head.index_uuid.as_deref()), (1, Some("u1")));
    assert!(head.writers.is_empty(), "no log to read: all published");
    // Taken at once, with no revocation, by anyone.
    let Acquisition::Won { head, taken_from } =
        heads.acquire("logs", 0, "n2", "en2", Some("u1")).unwrap()
    else {
        panic!("won");
    };
    assert_eq!((head.term, taken_from), (2, None));
}

#[test]
fn a_release_leaves_a_head_that_is_not_this_processes_at_that_term() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    let held = heads.read("logs", 0).unwrap().unwrap();
    for (node, eph, term, uuid) in [
        ("n2", "en1", 1, "u1"),
        ("n1", "en9", 1, "u1"),
        ("n1", "en1", 2, "u1"),
        ("n1", "en1", 1, "other"),
    ] {
        assert!(!heads.release("logs", 0, node, eph, term, uuid).unwrap());
        assert_eq!(heads.read("logs", 0).unwrap().unwrap(), held);
    }
    assert!(!heads.release("logs", 5, "n1", "en1", 1, "u1").unwrap());
}

#[test]
fn a_head_naming_a_node_alone_is_not_given_back() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    let nameless = oss_format::ShardHead {
        index: "logs".to_owned(),
        shard: 0,
        term: 1,
        owner_node_id: Some("n1".to_owned()),
        owner_ephemeral_id: None,
        lease_expires_at_millis: i64::MAX,
        index_uuid: Some("u1".to_owned()),
        writers: Vec::new(),
        sealed: false,
    };
    fleet
        .store
        .create_register(
            &shard_head_key(BASE, "logs", 0),
            &nameless.to_bytes().unwrap(),
        )
        .unwrap();
    assert!(!heads.release("logs", 0, "n1", "en1", 1, "u1").unwrap());
    assert_eq!(heads.read("logs", 0).unwrap().unwrap(), nameless);
}

#[test]
fn a_take_that_loses_the_swap_to_a_release_wins_the_unowned_head_at_once() {
    let fleet = Fleet::new();
    let owner = heads(&fleet);
    owner.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    let racing = crate::leases::Racing::new(fleet.store.clone());
    {
        // Between the take's read and its swap, the owner gives the shard back.
        let owner = heads(&fleet);
        let done = std::sync::atomic::AtomicBool::new(false);
        racing.set(move |_| {
            if !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                assert!(owner.release("logs", 0, "n1", "en1", 1, "u1").unwrap());
            }
        });
    }
    let store: Arc<dyn BlobStore> = racing;
    let clock: Arc<dyn LeaseClock> = fleet.clock.clone();
    let oracle = Arc::new(LivenessOracle::new(Arc::new(fleet.node())));
    let taker = ShardHeadStore::new(store, BASE, clock, TTL, oracle).unwrap();
    let Acquisition::Won { head, .. } = taker.acquire("logs", 0, "n1", "en1b", Some("u1")).unwrap()
    else {
        panic!("won, not refused by a head nobody owns");
    };
    assert_eq!(
        (head.term, head.owner_ephemeral_id.as_deref()),
        (2, Some("en1b"))
    );
}

#[test]
fn a_transfer_names_the_new_owner_at_the_next_term_in_one_read_and_one_swap() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    fleet.clock.advance(5_000);
    let before = fleet.total();
    let moved = heads
        .transfer("logs", 0, ("n1", "en1"), 1, "u1", ("n2", "en2"))
        .unwrap()
        .expect("transferred");
    assert_eq!(fleet.total() - before, 2, "one read and one swap");
    let head = heads.read("logs", 0).unwrap().unwrap();
    assert_eq!(head, moved);
    assert_eq!(head.term, 2);
    assert_eq!(head.owner_node_id.as_deref(), Some("n2"));
    assert_eq!(head.owner_ephemeral_id.as_deref(), Some("en2"));
    assert_eq!(head.index_uuid.as_deref(), Some("u1"));
    assert!(
        head.writers.is_empty(),
        "the holder published: no log to read"
    );
    assert!(head.lease_expires_at_millis > 0);
    // The old owner can no longer give it back or transfer it.
    assert!(!heads.release("logs", 0, "n1", "en1", 1, "u1").unwrap());
    assert_eq!(
        heads
            .transfer("logs", 0, ("n1", "en1"), 1, "u1", ("n3", "en3"))
            .unwrap(),
        None
    );
}

#[test]
fn a_transfer_leaves_a_head_that_is_not_this_processes_at_that_term() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    let held = heads.read("logs", 0).unwrap().unwrap();
    for (node, eph, term, uuid) in [
        ("n2", "en1", 1, "u1"),
        ("n1", "en9", 1, "u1"),
        ("n1", "en1", 2, "u1"),
        ("n1", "en1", 1, "other"),
    ] {
        assert_eq!(
            heads
                .transfer("logs", 0, (node, eph), term, uuid, ("n2", "en2"))
                .unwrap(),
            None
        );
        assert_eq!(heads.read("logs", 0).unwrap().unwrap(), held);
    }
    assert_eq!(
        heads
            .transfer("logs", 5, ("n1", "en1"), 1, "u1", ("n2", "en2"))
            .unwrap(),
        None
    );
}

#[test]
fn a_transfer_that_loses_its_swap_to_a_release_answers_none_and_writes_nothing() {
    let fleet = Fleet::new();
    let owner = heads(&fleet);
    owner.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    let racing = crate::leases::Racing::new(fleet.store.clone());
    {
        // Between the transfer's read and its swap, the head is given back.
        let other = heads(&fleet);
        let done = std::sync::atomic::AtomicBool::new(false);
        racing.set(move |_| {
            if !done.swap(true, std::sync::atomic::Ordering::SeqCst) {
                assert!(other.release("logs", 0, "n1", "en1", 1, "u1").unwrap());
            }
        });
    }
    let store: Arc<dyn BlobStore> = racing;
    let clock: Arc<dyn LeaseClock> = fleet.clock.clone();
    let oracle = Arc::new(LivenessOracle::new(Arc::new(fleet.node())));
    let mover = ShardHeadStore::new(store, BASE, clock, TTL, oracle).unwrap();
    assert_eq!(
        mover
            .transfer("logs", 0, ("n1", "en1"), 1, "u1", ("n2", "en2"))
            .unwrap(),
        None
    );
    let head = heads(&fleet).read("logs", 0).unwrap().unwrap();
    assert_eq!(head.owner_node_id, None, "the release stands");
    assert_eq!(head.term, 1);
}

/// A head written as `head`, raw.
#[test]
fn a_seal_is_set_by_its_owner_and_kept_by_takes_of_its_incarnation() {
    use oss_cluster::heads::Sealing;
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    // Not the owner, not the term, not the incarnation: nothing written.
    let (before, puts) = (fleet.total(), fleet.count(S3Op::Put));
    for (owner, term, uuid) in [
        (("n2", "en2"), 1, "u1"),
        (("n1", "en1"), 2, "u1"),
        (("n1", "en1"), 1, "u2"),
    ] {
        assert_eq!(
            heads.seal(("logs", 0), owner, term, uuid, true).unwrap(),
            Sealing::NotOwned
        );
    }
    assert_eq!(fleet.count(S3Op::Put), puts, "{}", fleet.total() - before);
    assert_eq!(
        heads
            .seal(("logs", 0), ("n1", "en1"), 1, "u1", true)
            .unwrap(),
        Sealing::Done
    );
    assert!(heads.read("logs", 0).unwrap().unwrap().sealed);
    // Asked again: a read, no write.
    let before = fleet.total();
    assert_eq!(
        heads
            .seal(("logs", 0), ("n1", "en1"), 1, "u1", true)
            .unwrap(),
        Sealing::Done
    );
    assert_eq!(fleet.total() - before, 1);
    // A take after the owner is gone keeps it; so does a release.
    fleet.clock.advance(TTL * 2);
    let Acquisition::Won { head, .. } = heads.acquire("logs", 0, "n2", "en2", Some("u1")).unwrap()
    else {
        panic!("won");
    };
    assert!(head.sealed);
    assert!(heads.release("logs", 0, "n2", "en2", 2, "u1").unwrap());
    assert!(heads.read("logs", 0).unwrap().unwrap().sealed);
    let Acquisition::Won { head, .. } = heads.acquire("logs", 0, "n2", "en2", Some("u1")).unwrap()
    else {
        panic!("won");
    };
    assert!(head.sealed);
    // Its owner clears it.
    assert_eq!(
        heads
            .seal(("logs", 0), ("n2", "en2"), head.term, "u1", false)
            .unwrap(),
        Sealing::Done
    );
    assert!(!heads.read("logs", 0).unwrap().unwrap().sealed);
    // A new incarnation of the name starts unsealed.
    heads
        .seal(("logs", 0), ("n2", "en2"), head.term, "u1", true)
        .unwrap();
    let Acquisition::Won { head, .. } = heads.acquire("logs", 0, "n3", "en3", Some("u2")).unwrap()
    else {
        panic!("won");
    };
    assert!(!head.sealed);
}

fn plant(fleet: &Fleet, head: &oss_format::ShardHead) {
    fleet
        .store
        .create_register(&shard_head_key(BASE, "logs", 0), &head.to_bytes().unwrap())
        .unwrap();
}

fn held_by_n1(writers: &[&str], ephemeral: Option<&str>) -> oss_format::ShardHead {
    oss_format::ShardHead {
        index: "logs".to_owned(),
        shard: 0,
        term: 3,
        owner_node_id: Some("n1".to_owned()),
        owner_ephemeral_id: ephemeral.map(str::to_owned),
        lease_expires_at_millis: i64::MAX,
        index_uuid: Some("u1".to_owned()),
        writers: writers.iter().map(|w| (*w).to_owned()).collect(),
        sealed: false,
    }
}

#[test]
fn a_transfer_keeps_the_writers_whose_logs_the_new_owner_reads() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    plant(&fleet, &held_by_n1(&["n0", "n9"], Some("en1")));
    let moved = heads
        .transfer("logs", 0, ("n1", "en1"), 3, "u1", ("n2", "en2"))
        .unwrap()
        .expect("transferred");
    assert_eq!(moved.writers, vec!["n0".to_owned(), "n9".to_owned()]);
    assert_eq!(moved.term, 4);
}

#[test]
fn a_head_naming_a_node_alone_or_handed_to_its_own_node_is_not_transferred() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    let nameless = held_by_n1(&[], None);
    plant(&fleet, &nameless);
    assert_eq!(
        heads
            .transfer("logs", 0, ("n1", "en1"), 3, "u1", ("n2", "en2"))
            .unwrap(),
        None
    );
    assert_eq!(heads.read("logs", 0).unwrap().unwrap(), nameless);
    let fleet = Fleet::new();
    let heads = self::heads(&fleet);
    let held = held_by_n1(&[], Some("en1"));
    plant(&fleet, &held);
    assert_eq!(
        heads
            .transfer("logs", 0, ("n1", "en1"), 3, "u1", ("n1", "en1b"))
            .unwrap(),
        None
    );
    assert_eq!(heads.read("logs", 0).unwrap().unwrap(), held);
}

#[test]
fn a_transfer_read_ahead_costs_one_read_and_its_swap_one_swap_and_a_head_changed_between_is_left() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    let before = fleet.total();
    let read = heads
        .transfer_read("logs", 0, ("n1", "en1"), 1, "u1", "n2")
        .unwrap()
        .expect("handable");
    assert_eq!(fleet.total() - before, 1, "one read");
    let before = fleet.total();
    let moved = heads
        .transfer_swap(read, ("n2", "en2"))
        .unwrap()
        .expect("swapped");
    assert_eq!(fleet.total() - before, 1, "one swap");
    assert_eq!(heads.read("logs", 0).unwrap().unwrap(), moved);
    assert_eq!(moved.term, 2);

    // A head that changed after its read is not swapped.
    heads.acquire("logs", 1, "n1", "en1", Some("u1")).unwrap();
    let read = heads
        .transfer_read("logs", 1, ("n1", "en1"), 1, "u1", "n2")
        .unwrap()
        .expect("handable");
    assert!(heads.release("logs", 1, "n1", "en1", 1, "u1").unwrap());
    let released = heads.read("logs", 1).unwrap().unwrap();
    assert_eq!(heads.transfer_swap(read, ("n2", "en2")).unwrap(), None);
    assert_eq!(heads.read("logs", 1).unwrap().unwrap(), released);
    // Nor is a head read for a hand-over to its own node.
    heads.acquire("logs", 2, "n1", "en1", Some("u1")).unwrap();
    assert!(
        heads
            .transfer_read("logs", 2, ("n1", "en1"), 1, "u1", "n1")
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_raised_head_is_taken_past_the_raised_term_and_a_lower_raise_leaves_it() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads.raise_unowned("f", 0, "Fu1", 7).unwrap();
    assert_eq!(heads.read("f", 0).unwrap().unwrap().term, 7);
    heads.raise_unowned("f", 0, "Fu1", 3).unwrap();
    assert_eq!(heads.read("f", 0).unwrap().unwrap().term, 7);
    let Acquisition::Won { head, .. } = heads.acquire("f", 0, "n1", "en1", Some("Fu1")).unwrap()
    else {
        panic!("an unowned raised head is taken");
    };
    assert_eq!(head.term, 8);
}

#[test]
fn an_owned_head_is_not_raised() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    heads.acquire("f", 0, "n1", "en1", Some("Fu1")).unwrap();
    assert!(matches!(
        heads.raise_unowned("f", 0, "Fu1", 9),
        Err(oss_cluster::ClusterError::Contended)
    ));
    assert_eq!(heads.read("f", 0).unwrap().unwrap().term, 1);
}

#[test]
fn a_head_an_earlier_index_of_the_name_left_is_replaced_unowned() {
    let fleet = Fleet::new();
    let heads = heads(&fleet);
    // The earlier index's writer holds its head at term 1.
    heads.acquire("f", 0, "n1", "en1", Some("old")).unwrap();
    heads.raise_unowned("f", 0, "Fu1", 4).unwrap();
    let head = heads.read("f", 0).unwrap().unwrap();
    assert_eq!(
        (head.term, head.owner_node_id, head.index_uuid.as_deref()),
        (4, None, Some("Fu1"))
    );
    assert!(head.writers.is_empty());
}
