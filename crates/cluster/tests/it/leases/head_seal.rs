//! A shard head's seal for a slot move (docs/specs/serverless-clusters,
//! AC-28): set by its owner, kept by takes and releases of its incarnation.

use oss_blob::S3Op;
use oss_cluster::heads::Acquisition;

use super::heads::heads;
use crate::leases::{Fleet, TTL, lease};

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
    // A hand-over to another process keeps it.
    let head = heads
        .transfer("logs", 0, ("n2", "en2"), head.term, "u1", ("n4", "en4"))
        .unwrap()
        .expect("handed");
    assert!(head.sealed);
    assert!(heads.read("logs", 0).unwrap().unwrap().sealed);
    // Its owner clears it.
    assert_eq!(
        heads
            .seal(("logs", 0), ("n4", "en4"), head.term, "u1", false)
            .unwrap(),
        Sealing::Done
    );
    assert!(!heads.read("logs", 0).unwrap().unwrap().sealed);
    // A new incarnation of the name starts unsealed.
    heads
        .seal(("logs", 0), ("n4", "en4"), head.term, "u1", true)
        .unwrap();
    let Acquisition::Won { head, .. } = heads.acquire("logs", 0, "n3", "en3", Some("u2")).unwrap()
    else {
        panic!("won");
    };
    assert!(!head.sealed);
}

#[test]
fn holds_says_whether_the_head_still_names_this_process_at_the_term() {
    let fleet = Fleet::new();
    fleet.node().renew(&lease("n1")).unwrap();
    let heads = heads(&fleet);
    assert!(
        !heads.holds(("logs", 0), ("n1", "en1"), 1, "u1").unwrap(),
        "no head"
    );
    heads.acquire("logs", 0, "n1", "en1", Some("u1")).unwrap();
    let before = fleet.total();
    assert!(heads.holds(("logs", 0), ("n1", "en1"), 1, "u1").unwrap());
    assert_eq!(fleet.total() - before, 1, "one read");
    assert!(!heads.holds(("logs", 0), ("n1", "en1"), 2, "u1").unwrap());
    assert!(!heads.holds(("logs", 0), ("n1", "en9"), 1, "u1").unwrap());
    assert!(!heads.holds(("logs", 0), ("n1", "en1"), 1, "u2").unwrap());
    // Taken by another process once the owner is gone.
    fleet.clock.advance(TTL * 2);
    heads.acquire("logs", 0, "n2", "en2", Some("u1")).unwrap();
    assert!(!heads.holds(("logs", 0), ("n1", "en1"), 1, "u1").unwrap());
}
