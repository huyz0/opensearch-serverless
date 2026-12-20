//! docs/specs/ebs-accept AC-6, the asker's side of EA-ii-c: a holder of an
//! `ebs` commit is told whom to copy from (this node first, never itself);
//! a holder whose sources held nothing is not cooled; a holder that cannot
//! read the sources is refused, never asked again without them; a hybrid
//! shard names none.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome};
use oss_transport::actions::copy_confirm::{
    CopyConfirmRequest, CopyConfirmResponse, MAX_CONFIRM_SOURCE_BYTES, Refusal,
};
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use super::{LONG, Scripted, entries, fleet, gates};
use crate::copy_gate::{CopyGates, LinkError, Mode, OwnKeep, ShardGate};

struct Directory;

impl RangeSource for Directory {
    fn get_range(
        &self,
        _: &str,
        _: ByteRange,
        _: &mut [u8],
        _: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        Err(BlobError::NotFound)
    }
}

struct Kept;

impl OwnKeep for Kept {
    fn keep_own(&self, _: &CopyConfirmRequest, _: &dyn RangeSource) -> Result<(), Refusal> {
        Ok(())
    }

    fn release_own(&self, _: &CopyConfirmRequest) -> bool {
        true
    }
}

type Answer =
    dyn Fn(&str, &CopyConfirmRequest) -> Result<CopyConfirmResponse, LinkError> + Send + Sync;

fn rig(on_disks: bool, answer: Box<Answer>) -> (Arc<CopyGates>, Arc<ShardGate>, Arc<Scripted>) {
    let link = Scripted::new(Box::new(move |lease, request| {
        answer(&lease.node_id, request)
    }));
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    assert!(gates.set_own_keep(Arc::new(Kept)));
    assert!(gates.set_index_on_disks(Box::new(move |_, _| Some(on_disks))));
    let gate = gates.for_shard("logs", "u1", 0);
    (gates, gate, link)
}

fn publish(gate: &ShardGate, generation: u64) -> GateVerdict {
    let entries = entries(&["_0.cfs"]);
    gate.confirm(
        &GateCommit {
            term: 3,
            generation,
            entries: &entries,
            source: Some(&Directory),
            claim: false,
        },
        LONG,
    )
}

fn confirm(node: &str) -> Result<CopyConfirmResponse, LinkError> {
    Ok(CopyConfirmResponse::Confirmed {
        ephemeral_id: format!("e-{node}"),
    })
}

#[test]
fn an_ebs_holder_is_told_to_copy_from_the_writer_then_holders_it_saw_confirm() {
    let first: Arc<Mutex<Option<String>>> = Arc::default();
    let seen = Arc::clone(&first);
    let (_, gate, link) = rig(
        true,
        Box::new(move |node, request| {
            let first = seen.lock().unwrap();
            // The holder of commit 10 cannot copy commit 11: a substitute.
            if request.generation == 11 && first.as_deref() == Some(node) {
                return Ok(CopyConfirmResponse::Refused(Refusal::NoPeerCopy));
            }
            confirm(node)
        }),
    );
    assert_eq!(publish(&gate, 10), GateVerdict::Enough);
    let sent = link.sent();
    assert_eq!(sent[0].1.sources, ["w"], "the writer first");
    let holder = sent[0].0.clone();
    *first.lock().unwrap() = Some(holder.clone());
    assert_eq!(publish(&gate, 11), GateVerdict::Enough);
    let later: Vec<_> = link.sent().into_iter().skip(sent.len()).collect();
    assert_eq!(later[0].0, holder);
    assert_eq!(later[0].1.sources, ["w"], "never itself");
    let substitute = later
        .iter()
        .find(|(n, _)| *n != holder)
        .expect("a substitute");
    assert_eq!(substitute.1.sources, ["w".to_owned(), holder]);
}

fn remembered(gate: &ShardGate, node: &str, ephemeral: &str, generation: u64) {
    gate.remember(
        node,
        crate::copy_gate::plan::Remembered {
            key: (3, generation),
            ephemeral: ephemeral.to_owned(),
            files: Arc::from(Vec::new()),
        },
    );
}

#[test]
fn sources_are_newest_first_live_and_never_for_a_later_commit() {
    let (_, gate, _) = rig(true, Box::new(|node, _| confirm(node)));
    remembered(&gate, "a1", "e-a1", 8);
    remembered(&gate, "b1", "e-b1", 9);
    remembered(&gate, "b2", "e-old", 9);
    remembered(&gate, "c1", "e-c1", 12);
    assert_eq!(
        gate.sources("x", (3, 10)),
        Some(vec!["w".to_owned(), "b1".to_owned(), "a1".to_owned()]),
        "b2 restarted, c1 holds a later commit"
    );
    assert_eq!(
        gate.sources("b1", (3, 10)),
        Some(vec!["w".to_owned(), "a1".to_owned()])
    );
    let (_, hybrid, _) = rig(false, Box::new(|node, _| confirm(node)));
    assert_eq!(hybrid.sources("x", (3, 10)), None);
}

#[test]
fn a_writer_whose_id_cannot_be_named_asks_no_holder() {
    let link = Scripted::confirming();
    let long = "w".repeat(MAX_CONFIRM_SOURCE_BYTES + 1);
    let leases = Arc::new(super::Fixed(Mutex::new(fleet().into())));
    let gates = CopyGates::with_clock(
        &long,
        "",
        leases as Arc<dyn crate::push_link::Leases>,
        Arc::clone(&link) as Arc<dyn crate::copy_gate::ConfirmLink>,
        crate::copy_gate::GateConfig {
            mode: Mode::Enforce,
            rule: oss_cluster::copies::CopyRule::new(2, 2).expect("rule"),
            deadline: LONG,
            rate: 0,
            spare: 0,
        },
        Box::new(|| super::NOW),
    );
    assert!(gates.set_own_keep(Arc::new(Kept)));
    assert!(gates.set_index_on_disks(Box::new(|_, _| Some(true))));
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(publish(&gate, 10), GateVerdict::Short);
    assert!(link.sent().is_empty(), "no holder asked");
    assert!(gates.stats().no_source.load(Ordering::Relaxed) > 0);
}

#[test]
fn a_holder_whose_sources_held_nothing_is_not_cooled() {
    let refused: Arc<Mutex<Option<String>>> = Arc::default();
    let first = Arc::clone(&refused);
    let (gates, gate, link) = rig(
        true,
        Box::new(move |node, _| {
            let mut first = first.lock().unwrap();
            if first.is_none() || first.as_deref() == Some(node) {
                *first = Some(node.to_owned());
                return Ok(CopyConfirmResponse::Refused(Refusal::NoPeerCopy));
            }
            confirm(node)
        }),
    );
    assert_eq!(publish(&gate, 10), GateVerdict::Enough, "a substitute");
    assert_eq!(gates.stats().no_source.load(Ordering::Relaxed), 1);
    let refused = refused.lock().unwrap().clone().unwrap();
    assert!(
        !gate.cooling(std::time::Instant::now()).contains(&refused),
        "not cooled"
    );
    assert!(link.sent().len() >= 2);
}

#[test]
fn a_holder_that_cannot_read_the_sources_is_refused_not_asked_without_them() {
    let (gates, gate, link) = rig(true, Box::new(|_, _| Err(LinkError::Malformed)));
    assert_eq!(publish(&gate, 10), GateVerdict::Short);
    assert_eq!(gates.stats().older_asks.load(Ordering::Relaxed), 0);
    assert!(
        link.sent().iter().all(|(_, r)| !r.sources.is_empty()),
        "never sent without its sources"
    );
}

#[test]
fn a_hybrid_shard_names_no_sources() {
    let (_, gate, link) = rig(false, Box::new(|node, _| confirm(node)));
    assert_eq!(publish(&gate, 10), GateVerdict::Enough);
    assert!(link.sent().iter().all(|(_, r)| r.sources.is_empty()));
}

/// One commit's extents, as a repair's or drain's look reads them.
fn extents() -> Arc<[oss_transport::actions::copy_confirm::CopyFile]> {
    Arc::from(vec![oss_transport::actions::copy_confirm::CopyFile {
        key: "segments/logs#u1#0/t=3/_0.cfs".to_owned(),
        offset: 0,
        len: 10,
    }])
}

// docs/specs/ebs-accept EA-v (AC-7)
#[test]
fn a_repairs_ask_counts_no_writer_and_names_the_commits_live_holders_never_itself() {
    let link = super::Scripted::confirming();
    // A repair's gates: no publisher tells them the mode.
    let (repair, _) = gates(fleet(), &link, Mode::Enforce);
    let gate = repair.for_shard("logs", "u1", 0);
    let named = ["gone".to_owned(), "c1".to_owned(), "w".to_owned()];
    let verdict = gate.keep_on_disks(((3, 10), &extents()), LONG, (&named, false));
    assert_eq!(verdict, GateVerdict::Enough);
    let sent = link.sent();
    // Two holders in two zones: no writer's copy counts.
    assert_eq!(sent.len(), 2, "{sent:?}");
    for (holder, ask) in &sent {
        let sources = &ask.sources;
        assert!(!sources.contains(holder), "never itself: {sources:?}");
        assert!(!sources.iter().any(|s| s == "gone"), "a live one only");
        let want: Vec<&str> = ["c1", "w"].into_iter().filter(|s| s != holder).collect();
        assert_eq!(
            sources[..want.len()],
            want,
            "the commit's first: {sources:?}"
        );
    }
    // A drain's node holds the shard: it comes first.
    let link = super::Scripted::confirming();
    let (repair, _) = gates(fleet(), &link, Mode::Enforce);
    let gate = repair.for_shard("logs", "u1", 0);
    let named = ["c1".to_owned()];
    gate.keep_on_disks(((3, 10), &extents()), LONG, (&named, true));
    let (holder, ask) = &link.sent()[0];
    let want: Vec<&str> = ["w", "c1"].into_iter().filter(|s| s != holder).collect();
    assert_eq!(ask.sources[..want.len()], want);
}

// docs/specs/ebs-accept EA-v (AC-7)
#[test]
fn past_the_named_nodes_come_the_remembered_holders_then_the_ranking() {
    // Holders that refuse: none is remembered by this ask.
    let link = super::Scripted::new(Box::new(|_, _| {
        Ok(CopyConfirmResponse::Refused(Refusal::NoPeerCopy))
    }));
    let (repair, _) = gates(fleet(), &link, Mode::Enforce);
    let gate = repair.for_shard("logs", "u1", 0);
    remembered(&gate, "b2", "e-b2", 9);
    let named = ["gone".to_owned(), "c1".to_owned()];
    gate.keep_on_disks(((3, 10), &extents()), LONG, (&named, false));
    let sources = gate.sources("a1", (3, 10)).expect("on node disks");
    // The live named node, the remembered holder, then the ranking's rest
    // (never this node, which holds nothing, nor the holder), each once.
    assert_eq!(sources, ["c1", "b2", "b1"]);
}

// docs/specs/ebs-health AC-6
#[test]
fn a_round_every_holder_of_which_had_no_source_finds_none() {
    let (_, gate, _) = rig(
        true,
        Box::new(|_, _| Ok(CopyConfirmResponse::Refused(Refusal::NoPeerCopy))),
    );
    assert_eq!(publish(&gate, 10), GateVerdict::Short);
    assert!(gate.found_none(), "every holder had no source");
    // One holder refusing otherwise may still have a copy.
    let first = std::sync::atomic::AtomicBool::new(true);
    let (_, gate, _) = rig(
        true,
        Box::new(move |_, _| {
            if first.swap(false, Ordering::SeqCst) {
                Err(LinkError::Malformed)
            } else {
                Ok(CopyConfirmResponse::Refused(Refusal::NoPeerCopy))
            }
        }),
    );
    assert_eq!(publish(&gate, 10), GateVerdict::Short);
    assert!(!gate.found_none(), "a refusal says nothing");
    let (_, gate, _) = rig(true, Box::new(|node, _| confirm(node)));
    assert_eq!(publish(&gate, 10), GateVerdict::Enough);
    assert!(!gate.found_none());
}
