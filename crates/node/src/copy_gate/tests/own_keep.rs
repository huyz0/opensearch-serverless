//! docs/specs/ebs-accept AC-6, the gate's side: a shard on node disks has
//! the writer keep its own copy, from the commit's source, before any
//! holder is asked; a keep that fails or cannot run refuses the publish,
//! and a shard not on node disks never keeps one.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome};
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, Refusal};
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use super::{LONG, Scripted, entries, fleet, gates};
use crate::copy_gate::{Mode, OwnKeep, ShardGate};

struct Directory;

impl RangeSource for Directory {
    fn get_range(
        &self,
        _key: &str,
        _range: ByteRange,
        _buf: &mut [u8],
        _sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        Err(BlobError::NotFound)
    }
}

/// Keeps as told, writing each keep into the log the link writes too.
struct Keeper {
    log: Arc<Mutex<Vec<String>>>,
    asks: Mutex<Vec<CopyConfirmRequest>>,
    refuse: Option<Refusal>,
    /// Answers taken before `refuse`, first first.
    script: Mutex<std::collections::VecDeque<Option<Refusal>>>,
    /// This node drains: its copies are kept and count for nothing.
    draining: std::sync::atomic::AtomicBool,
}

impl OwnKeep for Keeper {
    fn keep_own(&self, ask: &CopyConfirmRequest, _: &dyn RangeSource) -> Result<(), Refusal> {
        self.log.lock().unwrap().push("own".to_owned());
        self.asks.lock().unwrap().push(ask.clone());
        let next = self.script.lock().unwrap().pop_front();
        next.unwrap_or(self.refuse).map_or(Ok(()), Err)
    }

    fn keep_own_counted(
        &self,
        ask: &CopyConfirmRequest,
        source: &dyn RangeSource,
    ) -> Result<bool, Refusal> {
        self.keep_own(ask, source)
            .map(|()| !self.draining.load(Ordering::Relaxed))
    }

    fn draining(&self) -> bool {
        self.draining.load(Ordering::Relaxed)
    }

    fn release_own(&self, ask: &CopyConfirmRequest) -> bool {
        assert!(ask.release && ask.files.is_empty());
        let line = format!(
            "release {}/{} below {}",
            ask.index_uuid, ask.shard, ask.generation
        );
        self.log.lock().unwrap().push(line);
        true
    }

    fn drop_own(&self, ask: &CopyConfirmRequest) -> bool {
        let line = format!(
            "drop {}/{} at {}/{}",
            ask.index_uuid, ask.shard, ask.term, ask.generation
        );
        self.log.lock().unwrap().push(line);
        true
    }
}

struct Rig {
    gate: Arc<ShardGate>,
    gates: Arc<crate::copy_gate::CopyGates>,
    link: Arc<Scripted>,
    keeper: Arc<Keeper>,
    log: Arc<Mutex<Vec<String>>>,
}

fn rig(on_disks: Option<bool>, refuse: Option<Refusal>, installed: bool) -> Rig {
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    let logged = Arc::clone(&log);
    let link = Scripted::new(Box::new(move |lease, _| {
        logged.lock().unwrap().push(lease.node_id.clone());
        Ok(
            oss_transport::actions::copy_confirm::CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            },
        )
    }));
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let keeper = Arc::new(Keeper {
        log: Arc::clone(&log),
        asks: Mutex::default(),
        refuse,
        script: Mutex::default(),
        draining: std::sync::atomic::AtomicBool::new(false),
    });
    if installed {
        assert!(gates.set_own_keep(Arc::clone(&keeper) as Arc<dyn OwnKeep>));
    }
    assert!(gates.set_index_on_disks(Box::new(move |name, uuid| {
        (name == "logs" && uuid == "u1")
            .then_some(on_disks)
            .flatten()
    })));
    Rig {
        gate: gates.for_shard("logs", "u1", 0),
        gates,
        link,
        keeper,
        log,
    }
}

fn publish(gate: &ShardGate, source: Option<&dyn RangeSource>) -> GateVerdict {
    let entries = entries(&["_0.cfs", "_0.si"]);
    gate.confirm(
        &GateCommit {
            term: 3,
            generation: 10,
            entries: &entries,
            source,
            claim: false,
        },
        LONG,
    )
}

#[test]
fn a_shard_on_node_disks_keeps_its_own_copy_before_any_holder_is_asked() {
    let r = rig(Some(true), None, true);
    assert!(r.gate.keeps_own(), "its shard never stages");
    assert!(r.gate.ready());
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
    let log = r.log.lock().unwrap().clone();
    assert_eq!(log.first().map(String::as_str), Some("own"), "{log:?}");
    assert!(log.len() >= 2, "a holder asked after: {log:?}");
    let asks = r.keeper.asks.lock().unwrap();
    assert_eq!(asks.len(), 1);
    assert_eq!(
        (asks[0].term, asks[0].generation, asks[0].base),
        (3, 10, None)
    );
    assert_eq!((asks[0].index_uuid.as_str(), asks[0].shard), ("u1", 0));
    assert_eq!(asks[0].files.len(), 2);
    assert_eq!(r.gates.stats().own_kept.load(Ordering::Relaxed), 1);
}

#[test]
fn an_own_copy_that_is_not_kept_refuses_the_publish_and_asks_no_holder() {
    let r = rig(Some(true), Some(Refusal::NoRoom), true);
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Short);
    assert!(r.link.sent().is_empty(), "no holder asked");
    // A staged commit's flush carries no source: refused, never counted.
    let r = rig(Some(true), None, true);
    assert_eq!(publish(&r.gate, None), GateVerdict::Short);
    assert!(r.keeper.asks.lock().unwrap().is_empty());
    assert!(r.link.sent().is_empty(), "no holder asked");
    assert_eq!(r.gates.stats().own_refused.load(Ordering::Relaxed), 1);
}

#[test]
fn before_the_holder_is_installed_a_shard_on_node_disks_is_not_ready() {
    let r = rig(Some(true), None, false);
    assert!(!r.gate.ready());
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Short);
    assert!(r.link.sent().is_empty(), "no holder asked");
}

#[test]
fn a_shard_not_on_node_disks_keeps_no_own_copy() {
    let r = rig(Some(false), None, true);
    assert!(!r.gate.keeps_own());
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
    assert!(r.keeper.asks.lock().unwrap().is_empty());
    assert_eq!(r.gates.stats().own_kept.load(Ordering::Relaxed), 0);
}

#[test]
fn a_shard_opened_on_node_disks_keeps_its_own_copy_whatever_the_cache_says() {
    for cached in [None, Some(false)] {
        let r = rig(cached, None, true);
        assert!(!r.gate.keeps_own(), "not known yet: {cached:?}");
        r.gate.opened_on_disks();
        assert!(r.gate.keeps_own(), "{cached:?}");
        assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
        assert_eq!(r.keeper.asks.lock().unwrap().len(), 1, "{cached:?}");
    }
}

fn publish_at(gate: &ShardGate, generation: u64, names: &[&'static str]) -> GateVerdict {
    let entries = entries(names);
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

/// The base and file count of each ask the keeper was sent since `from`.
fn sent(keeper: &Keeper, from: usize) -> Vec<(Option<(u64, u64)>, usize)> {
    let asks = keeper.asks.lock().unwrap();
    asks[from..]
        .iter()
        .map(|a| (a.base, a.files.len()))
        .collect()
}

#[test]
fn the_writer_sends_itself_only_what_a_commit_adds_to_its_last_set() {
    let r = rig(Some(true), None, true);
    let first = ["_0.cfs", "_0.si"];
    let second = ["_0.cfs", "_0.si", "_1.cfs", "_1.si"];
    assert_eq!(publish_at(&r.gate, 10, &first), GateVerdict::Enough);
    assert_eq!(publish_at(&r.gate, 11, &second), GateVerdict::Enough);
    assert_eq!(sent(&r.keeper, 0), [(None, 2), (Some((3, 10)), 2)]);
    // Its set let go of: the increment is refused, the whole list sent.
    r.keeper
        .script
        .lock()
        .unwrap()
        .push_back(Some(Refusal::NeedWhole));
    let third = ["_0.cfs", "_0.si", "_1.cfs", "_1.si", "_2.cfs"];
    assert_eq!(publish_at(&r.gate, 12, &third), GateVerdict::Enough);
    assert_eq!(sent(&r.keeper, 2), [(Some((3, 11)), 1), (None, 5)]);
    // A keep that fails is forgotten: the next is a whole list.
    r.keeper
        .script
        .lock()
        .unwrap()
        .push_back(Some(Refusal::NoRoom));
    assert_eq!(publish_at(&r.gate, 13, &third), GateVerdict::Short);
    assert_eq!(publish_at(&r.gate, 14, &third), GateVerdict::Enough);
    assert_eq!(sent(&r.keeper, 4), [(Some((3, 12)), 0), (None, 5)]);
}

fn swapped(gate: &ShardGate, generation: u64) {
    let entries = entries(&["_0.cfs"]);
    gate.swapped(&GateCommit {
        term: 3,
        generation,
        entries: &entries,
        source: None,
        claim: false,
    });
}

fn released(r: &Rig) -> Vec<String> {
    let log = r.log.lock().unwrap();
    log.iter()
        .filter(|l| l.starts_with("release"))
        .cloned()
        .collect()
}

#[test]
fn after_its_commit_is_published_the_writer_lets_go_of_its_older_sets() {
    let r = rig(Some(true), None, true);
    assert_eq!(publish_at(&r.gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    swapped(&r.gate, 10);
    assert_eq!(released(&r), ["release u1/0 below 10"]);
    assert_eq!(r.gates.stats().own_released.load(Ordering::Relaxed), 1);
    // A swap of a commit its own copy was not kept for lets go of nothing.
    swapped(&r.gate, 11);
    r.keeper
        .script
        .lock()
        .unwrap()
        .push_back(Some(Refusal::NoRoom));
    assert_eq!(publish_at(&r.gate, 12, &["_0.cfs"]), GateVerdict::Short);
    swapped(&r.gate, 12);
    assert_eq!(released(&r).len(), 1);
    // A shard not on node disks keeps no own copy and lets go of none.
    let r = rig(Some(false), None, true);
    assert_eq!(publish_at(&r.gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    swapped(&r.gate, 10);
    assert!(released(&r).is_empty());
}

#[test]
fn a_file_merged_away_between_two_keeps_of_one_commit_sends_the_next_whole() {
    let r = rig(Some(true), None, true);
    // The same commit kept twice (its first round short), a merge between.
    assert_eq!(
        publish_at(&r.gate, 10, &["_0.cfs", "_0.si"]),
        GateVerdict::Enough
    );
    assert_eq!(
        publish_at(&r.gate, 10, &["_1.cfs", "_1.si"]),
        GateVerdict::Enough
    );
    // Its pins at that key hold both lists: the next commit goes to a new
    // set, so the merged-away files are not carried on.
    let third = ["_1.cfs", "_1.si", "_2.cfs"];
    assert_eq!(publish_at(&r.gate, 11, &third), GateVerdict::Enough);
    assert_eq!(
        sent(&r.keeper, 0),
        [(None, 2), (Some((3, 10)), 2), (None, 3)]
    );
}

// docs/specs/ebs-accept AC-7, ADR 0907
#[test]
fn the_manifest_names_the_holders_that_confirmed_a_shard_on_node_disks_and_only_that_commit() {
    let r = rig(Some(true), None, true);
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
    let asked: Vec<String> = r
        .log
        .lock()
        .unwrap()
        .iter()
        .filter(|l| *l != "own")
        .cloned()
        .collect();
    let entries = entries(&["_0.cfs", "_0.si"]);
    let at = |generation| GateCommit {
        term: 3,
        generation,
        entries: &entries,
        source: None,
        claim: false,
    };
    assert_eq!(
        r.gate.holders(&at(11)),
        Vec::<String>::new(),
        "another commit"
    );
    // The miss above left them for the commit they confirmed.
    let named = r.gate.holders(&at(10));
    assert!(!named.is_empty());
    assert!(
        named.iter().all(|n| asked.contains(n)),
        "{named:?} {asked:?}"
    );
    assert!(named.len() <= oss_format::MAX_HOLDERS);
    assert!(r.gate.holders(&at(10)).is_empty(), "taken once");
    // A hybrid shard's manifest stays as it was.
    let r = rig(Some(false), None, true);
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
    assert!(r.gate.holders(&at(10)).is_empty());
}

// docs/specs/ebs-accept AC-7, ADR 0907
#[test]
fn a_round_that_does_not_find_its_commit_enough_names_no_earlier_rounds_holders() {
    let r = rig(Some(true), None, true);
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
    // The swap never ran (a pack deadline passed): the next commit over the
    // same generation is not asked of anyone.
    // A shard on node disks enforces in every mode, so the round is made
    // short instead: with no source its own copy cannot be kept.
    assert_eq!(publish(&r.gate, None), GateVerdict::Short);
    let entries = entries(&["_0.cfs", "_0.si"]);
    let commit = GateCommit {
        term: 3,
        generation: 10,
        entries: &entries,
        source: None,
        claim: false,
    };
    assert!(r.gate.holders(&commit).is_empty());
}

// docs/specs/ebs-accept EA-v-d: while this node drains, the writer still
// keeps its own copy, the source holders copy from, but it counts for
// nothing: holders alone meet the rule, and a fleet that cannot is not
// ready.
#[test]
fn a_draining_writer_keeps_its_own_copy_as_a_source_and_never_counts_it() {
    let counted = rig(Some(true), None, true);
    assert_eq!(
        publish(&counted.gate, Some(&Directory)),
        GateVerdict::Enough
    );
    let asked = counted.link.sent().len();
    let r = rig(Some(true), None, true);
    r.keeper.draining.store(true, Ordering::Relaxed);
    assert!(r.gate.ready());
    assert_eq!(publish(&r.gate, Some(&Directory)), GateVerdict::Enough);
    let log = r.log.lock().unwrap().clone();
    assert_eq!(log.first().map(String::as_str), Some("own"), "{log:?}");
    let sent = r.link.sent();
    assert_eq!(sent.len(), asked + 1, "one holder more: {sent:?}");
    for (_, ask) in &sent {
        assert_eq!(ask.sources.first().map(String::as_str), Some("w"));
    }
    let stats = r.gates.stats();
    assert_eq!(stats.own_kept.load(Ordering::Relaxed), 1);
    assert_eq!(stats.own_uncounted.load(Ordering::Relaxed), 1);
    assert!(r.gates.stats_json().contains(r#""own_uncounted":1"#));
    // One holder besides the writer: enough with the writer's copy, not
    // without it.
    let few = vec![
        super::lease("w", "e-w", "a"),
        super::lease("b1", "e-b1", "b"),
    ];
    let link = Scripted::new(Box::new(|lease, _| {
        Ok(
            oss_transport::actions::copy_confirm::CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            },
        )
    }));
    let (gates, _) = gates(few, &link, Mode::Enforce);
    let keeper = Arc::clone(&r.keeper);
    assert!(gates.set_own_keep(keeper as Arc<dyn OwnKeep>));
    assert!(gates.set_index_on_disks(Box::new(|_, _| Some(true))));
    let gate = gates.for_shard("logs", "u1", 0);
    assert!(!gate.ready(), "holders alone cannot meet the rule");
    r.keeper.draining.store(false, Ordering::Relaxed);
    assert!(gate.ready(), "the writer's copy counts again");
    r.keeper.draining.store(true, Ordering::Relaxed);
    assert_eq!(publish(&gate, Some(&Directory)), GateVerdict::Short);
}

fn keep_at(gate: &ShardGate, (term, generation): (u64, u64)) -> GateVerdict {
    let entries = entries(&["_0.cfs"]);
    gate.confirm(
        &GateCommit {
            term,
            generation,
            entries: &entries,
            source: Some(&Directory),
            claim: false,
        },
        LONG,
    )
}

fn dropped(r: &Rig) -> Vec<String> {
    let log = r.log.lock().unwrap();
    log.iter()
        .filter(|l| l.starts_with("drop"))
        .cloned()
        .collect()
}

// docs/specs/metadata-on-state AC-44
#[test]
fn a_retake_over_the_same_generation_lets_go_of_the_writers_earlier_own_set() {
    let r = rig(Some(true), None, true);
    keep_at(&r.gate, (2, 10));
    keep_at(&r.gate, (3, 10));
    assert_eq!(dropped(&r), ["drop u1/0 at 2/10"]);
    // A later generation, or the same commit asked again, keeps the set.
    keep_at(&r.gate, (3, 11));
    keep_at(&r.gate, (3, 11));
    assert_eq!(dropped(&r).len(), 1);
    // A retake whose own keep fails lets go of nothing.
    r.keeper
        .script
        .lock()
        .unwrap()
        .push_back(Some(Refusal::NoRoom));
    assert_eq!(keep_at(&r.gate, (4, 11)), GateVerdict::Short);
    assert_eq!(dropped(&r).len(), 1);
}
