//! docs/specs/ebs-accept AC-2 at the role: a hand-over prepare of an `ebs`
//! shard is refused while a live node's build does not serve `ebs` indices.

use std::sync::Arc;

use super::writer_ebs_takeover::{Quorum, create_ebs, give_quorum_log, quorum};
use super::writer_takeover::{Cluster, Node, cluster, node_with};

/// A lease of node `id`, naming the `ebs` capability when `ebs`.
fn lease(id: &str, ebs: bool) -> oss_format::NodeLease {
    let mut lease = oss_format::NodeLease::new(id, "e", "a", 0);
    lease.version = Some("old".to_owned());
    lease.caps.ebs = ebs;
    lease
}

/// The GETs `c`'s store has served.
fn gets(c: &Cluster) -> u64 {
    use oss_blob::{BlobStore, S3Op};
    c.store
        .meter()
        .count(S3Op::Get)
        .saturating_add(c.store.meter().count(S3Op::GetRange))
}

/// node-2 over `c` with a quorum log, and the fleet it judges.
fn preparer(c: &Cluster, q: &Quorum) -> (Node, Arc<oss_node::writer::LiveLeases>) {
    let two = node_with(c, "node-2", 1, false, None, None);
    give_quorum_log(c, q, "node-2", &two, None);
    let fleet = Arc::new(oss_node::writer::LiveLeases::default());
    fleet.set(vec![lease("node-2", true), lease("node-old", false)].into());
    assert!(two.role.with_ebs_fleet(Arc::clone(&fleet)));
    (two, fleet)
}

/// docs/specs/ebs-accept AC-2: a hand-over of an `ebs` shard is refused
/// before the old holder lets go while a live node's build does not serve
/// `ebs` indices, even when the new owner has never seen the index (one
/// descriptor read), and prepared once every live node does, reading
/// nothing.
#[test]
fn a_hand_over_prepare_of_an_ebs_shard_is_refused_while_an_old_build_is_alive() {
    let c = cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    let (two, fleet) = preparer(&c, &q);
    // This node keeps no index cache: the prepare reads the index while
    // an old build is alive.
    let before = gets(&c);
    let refused = two
        .role
        .prepare(("logs", "u1"), 0, 1, 1)
        .expect_err("an old build is alive");
    assert!(
        refused.contains("node [node-old]") && refused.contains("does not serve ebs"),
        "{refused}"
    );
    assert!(gets(&c) > before, "the index was read");
    fleet.set(vec![lease("node-2", true)].into());
    let before = gets(&c);
    two.role
        .prepare(("logs", "u1"), 0, 1, 1)
        .expect("prepared once the old build is gone");
    assert_eq!(
        gets(&c),
        before,
        "no index read with every build serving ebs"
    );
}

/// A prepare whose index read fails, or names another incarnation, while
/// an old build is alive is refused: the hand-over's open would not check.
#[test]
fn a_hand_over_prepare_of_an_unreadable_index_is_refused_while_an_old_build_is_alive() {
    let c = cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    let (two, _fleet) = preparer(&c, &q);
    c.store.fail_next(oss_blob::S3Op::Get, 8);
    let refused = two
        .role
        .prepare(("logs", "u1"), 0, 1, 1)
        .expect_err("the index could not be read");
    assert!(
        refused.contains("could not be read while node [node-old]"),
        "{refused}"
    );
    let refused = two
        .role
        .prepare(("logs", "u0"), 0, 1, 1)
        .expect_err("another incarnation");
    assert!(refused.contains("could not be read"), "{refused}");
}
