//! docs/specs/ebs-own-reopen AC-1 at the role: an `ebs` shard whose quorum
//! append was refused, which its writer then let go, reopens on that
//! writer at the next write once the log acks again, from its own log,
//! with every acknowledged write kept.

use oss_writer::bulk::ItemResult;

use super::writer_ebs_takeover::{create_ebs, give_quorum_log, quorum, takeover};
use super::writer_takeover::{cluster, node_with, seq, write};

#[test]
fn a_shard_whose_append_was_refused_reopens_from_its_own_log() {
    let c = cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    let (taking, predecessors) = takeover(&c);
    let one = node_with(&c, "node-1", 1, true, Some(taking), None);
    let log = give_quorum_log(&c, &q, "node-1", &one, Some(&predecessors));
    assert_eq!(seq(&write(&one.role, "a")), 0);
    assert_eq!(seq(&write(&one.role, "b")), 1);
    // Both peers in other zones stop answering: the append is refused.
    q.replicas.kill("node-2");
    q.replicas.kill("p-c");
    match write(&one.role, "c") {
        ItemResult::Failed { status, .. } => assert_eq!(status, 503),
        other => panic!("{other:?}"),
    }
    q.replicas.revive("node-2");
    q.replicas.revive("p-c");
    // `c` failed with its outcome unknown: kept where the close's seal
    // quorum held it, else dropped. `a` and `b` were acknowledged.
    let next = seq(&write(&one.role, "d"));
    assert!((2..=3).contains(&next), "after a and b: {next}");
    assert_eq!(
        log.quorum_stats().expect("stats").rolled_reopen,
        1,
        "reopened by closing its own epoch"
    );
    // `a` and `b` were replayed: writing them again updates them.
    for id in ["a", "b"] {
        assert_eq!(version(&write(&one.role, id)), 2, "{id} kept");
    }
}

fn version(result: &ItemResult) -> i64 {
    match result {
        ItemResult::Written { written, .. } => written.version,
        other => panic!("{other:?}"),
    }
}
