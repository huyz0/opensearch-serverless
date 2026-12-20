//! docs/specs/ebs-own-reopen AC-1 at the role: an `ebs` shard whose quorum
//! append was refused, which its writer then let go, reopens on that
//! writer at the next write once the log acks again, from its own log,
//! with every acknowledged write kept.

use oss_writer::bulk::ItemResult;

use super::writer_ebs_takeover::{
    create_ebs, give_quorum_log, give_quorum_log_admitting, head_of, quorum, takeover,
};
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

// docs/specs/ebs-own-reopen AC-5 at the node: a successor on another node
// takes the shard at the same moment its writer reopens it. The shard
// head's swap leaves one holder, and every acknowledged write is on it.
#[test]
fn a_successor_racing_the_reopen_leaves_one_head_holder_and_loses_nothing() {
    let c = cluster();
    let q = quorum();
    create_ebs(&c, "logs", "u1");
    let (taking, predecessors) = takeover(&c);
    // node-1 judges heads by the clock; node-2 an hour on, so it may take
    // node-1's head at any moment.
    // Both committers check the head as a node's do: two live writers race.
    let one = node_with(&c, "node-1", 1, false, Some(taking), None);
    let admits = Box::new(one.head_admission());
    give_quorum_log_admitting(&c, &q, ("node-1", &one), Some(&predecessors), admits);
    let (taking_two, predecessors_two) = takeover(&c);
    let two = node_with(&c, "node-2", 2, true, Some(taking_two), None);
    let admits = Box::new(two.head_admission());
    give_quorum_log_admitting(&c, &q, ("node-2", &two), Some(&predecessors_two), admits);
    assert_eq!(seq(&write(&one.role, "a")), 0);
    assert_eq!(seq(&write(&one.role, "b")), 1);
    q.replicas.kill("node-2");
    q.replicas.kill("p-c");
    assert!(matches!(
        write(&one.role, "c"),
        ItemResult::Failed { status: 503, .. }
    ));
    q.replicas.revive("node-2");
    q.replicas.revive("p-c");
    // The reopen on node-1 and the takeover on node-2 at once.
    let barrier = std::sync::Barrier::new(2);
    let (d, e) = std::thread::scope(|s| {
        let d = s.spawn(|| {
            barrier.wait();
            write(&one.role, "d")
        });
        let e = s.spawn(|| {
            barrier.wait();
            write(&two.role, "e")
        });
        (d.join().unwrap(), e.join().unwrap())
    });
    // After the race the head names one holder.
    let holder = head_of(&c).owner_node_id.expect("a holder");
    let winner = if holder == "node-2" { &two } else { &one };
    // Every acknowledged write is on the holder: writing it again makes
    // its second version.
    let mut acked = vec!["a", "b"];
    if matches!(d, ItemResult::Written { .. }) {
        acked.push("d");
    }
    if matches!(e, ItemResult::Written { .. }) {
        acked.push("e");
    }
    for id in acked {
        assert_eq!(
            version(&write(&winner.role, id)),
            2,
            "{id} kept: {d:?} {e:?}"
        );
    }
}
