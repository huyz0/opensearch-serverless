//! docs/specs/ebs-accept EA-v-e (AC-7): a repair's gates ask their own
//! node as a holder of a shard on node disks, so a fleet left with as many
//! live nodes as the rule's copies still confirms; a drain's gates and a
//! publish never ask their own node.

use std::sync::Arc;

use oss_transport::actions::copy_confirm::{CopyConfirmResponse, CopyFile, Refusal};
use oss_writer::publish::GateVerdict;

use super::{LONG, Scripted, gates, lease};
use crate::copy_gate::Mode;

/// What is left of a three-zone fleet after a loss: this node `w` and one
/// other.
fn left() -> Vec<oss_format::NodeLease> {
    vec![lease("w", "e-w", "a"), lease("b1", "e-b1", "b")]
}

fn extents() -> Arc<[CopyFile]> {
    Arc::from(vec![CopyFile {
        key: "segments/logs#u1#0/t=3/_0.cfs".to_owned(),
        offset: 0,
        len: 10,
    }])
}

#[test]
fn a_repairs_gates_ask_their_own_node_as_a_holder_and_meet_the_rule() {
    let link = Scripted::confirming();
    let (repair, _) = gates(left(), &link, Mode::Enforce);
    repair.ask_self();
    let gate = repair.for_shard("logs", "u1", 0);
    // The commit names its lost holder and its writer, this node.
    let named = ["x".to_owned(), "w".to_owned()];
    let verdict = gate.keep_on_disks(((3, 10), &extents()), LONG, (&named, false));
    assert_eq!(verdict, GateVerdict::Enough);
    let mut asked = link.nodes();
    asked.sort();
    assert_eq!(asked, ["b1", "w"], "this node asked as a holder");
    for (holder, ask) in link.sent() {
        // Each copies from the other, never from itself nor the lost one.
        let other = if holder == "w" { "b1" } else { "w" };
        assert_eq!(ask.sources, [other], "{holder}");
    }
}

#[test]
fn this_node_is_named_a_source_only_when_named_or_holding() {
    // Holders that refuse: none is remembered by this ask.
    let link = Scripted::new(Box::new(|_, _| {
        Ok(CopyConfirmResponse::Refused(Refusal::NoPeerCopy))
    }));
    let (repair, _) = gates(left(), &link, Mode::Enforce);
    repair.ask_self();
    let gate = repair.for_shard("logs", "u1", 0);
    let named = ["x".to_owned()];
    gate.keep_on_disks(((3, 10), &extents()), LONG, (&named, false));
    assert_eq!(gate.sources("b1", (3, 10)), Some(Vec::new()));
    assert_eq!(gate.sources("w", (3, 10)), Some(vec!["b1".to_owned()]));
    gate.keep_on_disks(((3, 10), &extents()), LONG, (&named, true));
    assert_eq!(gate.sources("b1", (3, 10)), Some(vec!["w".to_owned()]));
}

#[test]
fn a_drains_gates_never_ask_their_own_node() {
    let link = Scripted::confirming();
    let (drain, _) = gates(left(), &link, Mode::Enforce);
    let gate = drain.for_shard("logs", "u1", 0);
    let named = ["x".to_owned(), "w".to_owned()];
    let verdict = gate.keep_on_disks(((3, 10), &extents()), LONG, (&named, true));
    assert_eq!(verdict, GateVerdict::Short);
    assert_eq!(link.nodes(), ["b1"]);
}

#[test]
fn a_repairs_gates_never_ask_their_own_node_where_the_object_store_counts() {
    let link = Scripted::confirming();
    let (repair, _) = gates(left(), &link, Mode::Enforce);
    repair.ask_self();
    let gate = repair.for_shard("logs", "u1", 0);
    let verdict = gate.keep(
        oss_cluster::copies::WriterCopy::Regional,
        (3, 10),
        &extents(),
        LONG,
    );
    assert_eq!(verdict, GateVerdict::Enough);
    assert_eq!(link.nodes(), ["b1"]);
    let rule = oss_cluster::copies::CopyRule::new(2, 2).expect("rule");
    let leases = left();
    let ranked = gate.ranked(
        rule,
        oss_cluster::copies::WriterCopy::Regional,
        &leases,
        super::NOW,
    );
    assert_eq!(ranked, ["b1"], "never this node");
    let ranked = gate.ranked(
        rule,
        oss_cluster::copies::WriterCopy::Absent,
        &leases,
        super::NOW,
    );
    assert!(ranked.contains(&"w"), "{ranked:?}");
}
