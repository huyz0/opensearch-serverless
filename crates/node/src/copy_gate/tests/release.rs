//! docs/specs/ebs-disk-weights AC-9: after a published commit, each holder
//! the gate remembers but did not ask for it gets one release.

use oss_format::DiskClass;
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use std::sync::atomic::Ordering;

use oss_transport::actions::copy_confirm::{CopyConfirmResponse, Refusal};

use super::{Fixed, Mode, Scripted, ask, entries, fleet, gates};

fn swapped(gate: &dyn CopyGate, generation: u64) {
    let entries = entries(&["_0.cfs"]);
    gate.swapped(&GateCommit {
        term: 3,
        generation,
        entries: &entries,
        source: None,
        claim: false,
    });
}

fn releases(link: &Scripted) -> Vec<(String, u64)> {
    link.sent()
        .into_iter()
        .filter(|(_, r)| r.release)
        .map(|(n, r)| {
            assert!(r.base.is_none() && r.files.is_empty(), "{r:?}");
            assert_eq!(r.term, 3);
            (n, r.generation)
        })
        .collect()
}

fn without(leases: &Fixed, node: &str) {
    let mut held = leases.0.lock().expect("leases");
    let now: Vec<_> = held.iter().filter(|l| l.node_id != node).cloned().collect();
    *held = now.into();
}

fn flood(leases: &Fixed, node: &str) {
    let mut held = leases.0.lock().expect("leases");
    let mut now: Vec<_> = held.iter().cloned().collect();
    for lease in &mut now {
        if lease.node_id == node {
            lease.disk = DiskClass::Flood;
        }
    }
    *held = now.into();
}

// docs/specs/ebs-disk-weights AC-9
#[test]
fn a_holder_the_gate_stopped_asking_is_released_once_after_the_swap() {
    let link = Scripted::confirming();
    let (gates, leases) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    let first = link.nodes();
    assert_eq!(first.len(), 1, "{first:?}");
    swapped(&*gate, 10);
    // The same holder again: nothing to release.
    assert_eq!(ask(&gate, 11, &["_0.cfs"]), GateVerdict::Enough);
    swapped(&*gate, 11);
    assert!(releases(&link).is_empty(), "{:?}", link.sent());
    // Its disk fills: another holder keeps the next commit.
    flood(&leases, &first[0]);
    assert_eq!(ask(&gate, 12, &["_0.cfs"]), GateVerdict::Enough);
    assert!(releases(&link).is_empty(), "nothing before the swap");
    swapped(&*gate, 12);
    assert_eq!(releases(&link), [(first[0].clone(), 12)]);
    assert_eq!(gates.stats().released.load(Ordering::Relaxed), 1);
    // Forgotten: told once.
    swapped(&*gate, 12);
    assert_eq!(ask(&gate, 13, &["_0.cfs"]), GateVerdict::Enough);
    swapped(&*gate, 13);
    assert_eq!(releases(&link).len(), 1);
}

// docs/specs/ebs-disk-weights AC-9
#[test]
fn no_release_for_a_commit_the_gate_did_not_ask_about_or_a_holder_it_asked() {
    // Every holder refuses the second commit: asked, so not released, and
    // the commit is short.
    let link = Scripted::new(Box::new(|lease, request| {
        if request.generation == 11 {
            Ok(CopyConfirmResponse::Refused(Refusal::Busy))
        } else {
            Ok(CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            })
        }
    }));
    let (gates, _leases) = gates(fleet(), &link, Mode::Observe);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    swapped(&*gate, 10);
    // Observe swaps a short commit anyway; whoever refused was asked.
    assert_eq!(ask(&gate, 11, &["_0.cfs"]), GateVerdict::Enough);
    swapped(&*gate, 11);
    // A swap the gate never asked about tells nobody.
    swapped(&*gate, 40);
    assert!(releases(&link).is_empty(), "{:?}", link.sent());
}

// docs/specs/ebs-disk-weights AC-9
#[test]
fn releases_share_one_deadline() {
    let link = Scripted::confirming();
    let (gates, leases) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    // Two commits each kept by a holder whose disk then fills; the third
    // holder keeps the commit that swaps.
    let mut kept = Vec::new();
    for generation in [10, 11, 12] {
        let before = link.nodes().len();
        assert_eq!(ask(&gate, generation, &["_0.cfs"]), GateVerdict::Enough);
        let holder = link.nodes()[before].clone();
        if generation < 12 {
            flood(&leases, &holder);
        }
        kept.push(holder);
    }
    swapped(&*gate, 12);
    let mut released = releases(&link);
    released.sort();
    let mut want = vec![(kept[0].clone(), 12), (kept[1].clone(), 12)];
    want.sort();
    assert_eq!(released, want);
    let deadlines: Vec<_> = link
        .deadlines()
        .into_iter()
        .rev()
        .take(2)
        .map(|(_, at)| at)
        .collect();
    assert_eq!(deadlines[0], deadlines[1], "one deadline for the batch");
}

// docs/specs/ebs-disk-weights AC-9
#[test]
fn a_holder_with_no_lease_is_forgotten_without_a_call() {
    let link = Scripted::confirming();
    let (gates, leases) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    let first = link.nodes()[0].clone();
    without(&leases, &first);
    assert_eq!(ask(&gate, 11, &["_0.cfs"]), GateVerdict::Enough);
    let calls = link.sent().len();
    swapped(&*gate, 11);
    assert_eq!(link.sent().len(), calls, "no call to a node with no lease");
    assert_eq!(gates.stats().released.load(Ordering::Relaxed), 0);
}

// docs/specs/ebs-repair-walk AC-5
#[test]
fn a_repair_or_drain_keep_never_sends_a_release() {
    let link = Scripted::confirming();
    let (gates, leases) = gates(fleet(), &link, Mode::Enforce);
    let gate = gates.for_shard("logs", "u1", 0);
    let files: std::sync::Arc<[_]> = vec![super::file("_0.cfs")].into();
    let writer = oss_cluster::copies::WriterCopy::Regional;
    let budget = std::time::Duration::from_secs(5);
    assert_eq!(
        gate.keep(writer, (3, 10), &files, budget),
        GateVerdict::Enough
    );
    let first = link.nodes();
    flood(&leases, &first[0]);
    assert_eq!(
        gate.keep(writer, (3, 11), &files, budget),
        GateVerdict::Enough
    );
    assert_eq!(
        gate.keep(writer, (3, 12), &files, budget),
        GateVerdict::Enough
    );
    assert!(releases(&link).is_empty(), "{:?}", link.sent());
}
