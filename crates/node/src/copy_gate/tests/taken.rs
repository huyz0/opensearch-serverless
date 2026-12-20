//! docs/specs/ebs-accept EA-iii-b, the gate's side: a successor keeps the
//! commit it opens from from the live predecessor first, then the shard's
//! ranked nodes, never itself; the kept set is the base of its first own
//! keep, which then sends only what the commit adds.

// ARITH: test clock values are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use oss_blob::copy::RangeSource;
use oss_blob::{BlobError, BlobResult, ByteRange, ChunkSink, GetOutcome};
use oss_format::{ShardRef, encode_manifest};
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, Refusal};
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use super::{LONG, NOW, Scripted, entries, fleet, gates, lease};
use crate::copy_gate::{CopyGates, Mode, OwnKeep, STANDBY_DEADLINE, ShardGate, TAKEN_DEADLINE};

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

/// Records every keep; a successor's keep answers `taken`.
struct Keeper {
    own: Mutex<Vec<CopyConfirmRequest>>,
    taken: Mutex<Vec<(CopyConfirmRequest, Option<std::time::Instant>)>>,
    refuse: Option<Refusal>,
    /// The own sets let go of, by term and generation.
    dropped: Mutex<Vec<(u64, u64)>>,
}

impl OwnKeep for Keeper {
    fn keep_own(&self, ask: &CopyConfirmRequest, _: &dyn RangeSource) -> Result<(), Refusal> {
        self.own.lock().unwrap().push(ask.clone());
        Ok(())
    }

    fn release_own(&self, _: &CopyConfirmRequest) -> bool {
        true
    }

    fn drop_own(&self, ask: &CopyConfirmRequest) -> bool {
        self.dropped
            .lock()
            .unwrap()
            .push((ask.term, ask.generation));
        true
    }

    fn keep_taken(
        &self,
        ask: &CopyConfirmRequest,
        until: Option<std::time::Instant>,
    ) -> Result<(), Refusal> {
        self.taken.lock().unwrap().push((ask.clone(), until));
        self.refuse.map_or(Ok(()), Err)
    }
}

fn rig(
    leases: Vec<oss_format::NodeLease>,
    refuse: Option<Refusal>,
) -> (Arc<CopyGates>, Arc<Keeper>) {
    let (gates, keeper, _) = linked(leases, refuse);
    (gates, keeper)
}

fn linked(
    leases: Vec<oss_format::NodeLease>,
    refuse: Option<Refusal>,
) -> (Arc<CopyGates>, Arc<Keeper>, Arc<Scripted>) {
    let link = Scripted::new(Box::new(|lease, _| {
        Ok(
            oss_transport::actions::copy_confirm::CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            },
        )
    }));
    let (gates, _) = gates(leases, &link, Mode::Enforce);
    let keeper = Arc::new(Keeper {
        own: Mutex::default(),
        taken: Mutex::default(),
        refuse,
        dropped: Mutex::default(),
    });
    assert!(gates.set_own_keep(Arc::clone(&keeper) as Arc<dyn OwnKeep>));
    assert!(gates.set_index_on_disks(Box::new(|_, _| Some(true))));
    assert!(!gates.can_keep_taken(), "no local copies yet");
    assert!(gates.set_on_disks_store(Arc::new(oss_blob::Emulator::new(1 << 20, 1))));
    assert!(gates.can_keep_taken());
    (gates, keeper, link)
}

const AT: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "u1",
    shard: 0,
};

/// The commit the register names: `_0.cfs` and `_0.si` at term 2.
fn register() -> Vec<u8> {
    encode_manifest(2, None, &entries(&["_0.cfs", "_0.si"]), -1, -1).unwrap()
}

#[test]
fn the_live_predecessor_is_asked_first_then_the_ranked_nodes_never_this_one() {
    let (gates, keeper) = rig(fleet(), None);
    let before = std::time::Instant::now();
    assert!(gates.keep_taken(&AT, (&register(), 7), Some("b2")).is_ok());
    let taken = keeper.taken.lock().unwrap();
    let (ask, until) = &taken[0];
    assert_eq!(ask.sources.first().map(String::as_str), Some("b2"));
    assert!(!ask.sources.iter().any(|s| s == "w"), "{:?}", ask.sources);
    assert_eq!(
        ask.sources.len(),
        4,
        "every other live node: {:?}",
        ask.sources
    );
    assert_eq!((ask.term, ask.generation, ask.base), (2, 7, None));
    assert_eq!(ask.files.len(), 2);
    let until = until.expect("a deadline");
    assert!(until >= before + TAKEN_DEADLINE && until <= before + TAKEN_DEADLINE * 2);
    assert_eq!(gates.stats().taken_kept.load(Ordering::Relaxed), 1);
}

#[test]
fn a_predecessor_whose_lease_ran_out_is_not_asked_first() {
    let mut leases = fleet();
    let mut dead = lease("d", "e-d", "b");
    dead.expires_at_millis = NOW - 1;
    leases.push(dead);
    let (gates, keeper) = rig(leases, None);
    assert!(gates.keep_taken(&AT, (&register(), 7), Some("d")).is_ok());
    let taken = keeper.taken.lock().unwrap();
    assert!(
        !taken[0].0.sources.iter().any(|s| s == "d"),
        "{:?}",
        taken[0].0.sources
    );
    assert!(!taken[0].0.sources.is_empty());
}

#[test]
fn the_first_publish_after_a_take_keeps_only_what_it_adds() {
    let (gates, keeper) = rig(fleet(), None);
    let seed = gates.keep_taken(&AT, (&register(), 7), None).unwrap();
    // Planted once the shard opened.
    gates.seed_taken(&AT, seed);
    let gate = gates.for_shard("logs", "u1", 0);
    let entries = entries(&["_0.cfs", "_0.si", "_1.cfs"]);
    let verdict = gate.confirm(
        &GateCommit {
            term: 3,
            generation: 7,
            entries: &entries,
            source: Some(&Directory),
            claim: false,
        },
        LONG,
    );
    assert_eq!(verdict, GateVerdict::Enough);
    let own = keeper.own.lock().unwrap();
    assert_eq!(own[0].base, Some((2, 7)), "over the set it opened from");
    assert_eq!(own[0].files.len(), 1, "only the new file");
}

#[test]
fn a_refused_or_unreadable_keep_refuses_and_leaves_no_base() {
    let (gates, keeper) = rig(fleet(), Some(Refusal::NoPeerCopy));
    assert_eq!(
        gates.keep_taken(&AT, (&register(), 7), None).map(|_| ()),
        Err(Refusal::NoPeerCopy)
    );
    assert_eq!(
        gates
            .keep_taken(&AT, (b"not a manifest", 7), None)
            .map(|_| ()),
        Err(Refusal::CopyFailed)
    );
    assert_eq!(
        keeper.taken.lock().unwrap().len(),
        1,
        "nothing asked for bad bytes"
    );
    assert_eq!(gates.stats().taken_refused.load(Ordering::Relaxed), 2);
    let gate = gates.for_shard("logs", "u1", 0);
    let entries = entries(&["_0.cfs"]);
    let _ = gate.confirm(
        &GateCommit {
            term: 3,
            generation: 7,
            entries: &entries,
            source: Some(&Directory),
            claim: false,
        },
        LONG,
    );
    assert_eq!(keeper.own.lock().unwrap()[0].base, None, "sent whole");
}

#[test]
fn with_no_keeper_a_take_is_refused_as_off() {
    let link = Scripted::new(Box::new(|_, _| Err(crate::copy_gate::LinkError::Lost)));
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    assert!(!gates.can_keep_taken(), "no keeper, no local copies");
    assert_eq!(
        gates.keep_taken(&AT, (&register(), 7), None).map(|_| ()),
        Err(Refusal::Off)
    );
}

#[test]
fn a_kept_set_not_planted_leaves_the_first_publish_whole() {
    let (gates, keeper) = rig(fleet(), None);
    assert!(gates.keep_taken(&AT, (&register(), 7), None).is_ok());
    let gate = gates.for_shard("logs", "u1", 0);
    let entries = entries(&["_0.cfs", "_0.si", "_1.cfs"]);
    let _ = gate.confirm(
        &GateCommit {
            term: 3,
            generation: 7,
            entries: &entries,
            source: Some(&Directory),
            claim: false,
        },
        LONG,
    );
    assert_eq!(
        keeper.own.lock().unwrap()[0].base,
        None,
        "an open that failed plants nothing"
    );
}

#[test]
fn at_most_eight_sources_are_named_none_longer_than_an_id_may_be() {
    let mut leases = fleet();
    for i in 0..10 {
        leases.push(lease(&format!("x{i}"), &format!("e-x{i}"), "b"));
    }
    let long = "l".repeat(65);
    leases.push(lease(&long, "e-long", "c"));
    let (gates, keeper) = rig(leases, None);
    assert!(gates.keep_taken(&AT, (&register(), 7), Some(&long)).is_ok());
    let sources = keeper.taken.lock().unwrap()[0].0.sources.clone();
    assert_eq!(sources.len(), 8, "{sources:?}");
    assert!(!sources.iter().any(|s| s.len() > 64), "{sources:?}");
}

// docs/specs/ebs-accept EA-iii design D4
#[test]
fn a_standbys_keep_names_the_holder_first_asks_in_the_bulk_class_and_counts_apart() {
    let (gates, keeper) = rig(fleet(), None);
    let before = std::time::Instant::now();
    assert!(
        gates
            .keep_standby(&AT, (&register(), 7), Some("b2"))
            .is_ok()
    );
    assert!(gates.keep_taken(&AT, (&register(), 7), Some("b2")).is_ok());
    let taken = keeper.taken.lock().unwrap();
    let (standby, until) = &taken[0];
    assert_eq!(standby.sources.first().map(String::as_str), Some("b2"));
    assert!(standby.bulk, "behind writers' asks");
    assert!(!taken[1].0.bulk, "a take is a writer's ask");
    let until = until.expect("a deadline");
    assert!(until >= before + STANDBY_DEADLINE && until < before + TAKEN_DEADLINE);
    let stats = gates.stats();
    let count = |c: &std::sync::atomic::AtomicU64| c.load(Ordering::Relaxed);
    assert_eq!(
        (count(&stats.standby_kept), count(&stats.taken_kept)),
        (1, 1)
    );
    drop(taken);
    let (gates, _) = rig(fleet(), Some(Refusal::NoPeerCopy));
    assert!(gates.keep_standby(&AT, (&register(), 7), None).is_err());
    let stats = gates.stats();
    assert_eq!(
        (count(&stats.standby_refused), count(&stats.taken_refused)),
        (1, 0)
    );
}

// docs/specs/ebs-accept AC-8 (EA-vi design U)
#[test]
fn the_nodes_a_take_copied_from_are_let_go_after_the_first_publish_unless_asked() {
    let (gates, _keeper, link) = linked(fleet(), None);
    let seed = gates.keep_taken(&AT, (&register(), 7), Some("b2")).unwrap();
    gates.seed_taken(&AT, seed);
    let gate = gates.for_shard("logs", "u1", 0);
    let entries = entries(&["_0.cfs", "_0.si", "_1.cfs"]);
    let commit = GateCommit {
        term: 3,
        generation: 7,
        entries: &entries,
        source: Some(&Directory),
        claim: false,
    };
    assert_eq!(gate.confirm(&commit, LONG), GateVerdict::Enough);
    let sent = link.sent();
    let asked: Vec<&String> = sent
        .iter()
        .filter(|(_, r)| !r.release)
        .map(|(n, _)| n)
        .collect();
    assert!(
        asked
            .iter()
            .all(|n| sent.iter().any(|(m, r)| m == *n && r.base.is_none())),
        "a source asked gets the whole list, never an increment: {sent:?}"
    );
    gate.swapped(&commit);
    let mut released: Vec<String> = link
        .sent()
        .into_iter()
        .filter(|(_, r)| r.release && r.generation == 7)
        .map(|(n, _)| n)
        .collect();
    released.sort();
    let mut want: Vec<String> = ["a1", "b1", "b2", "c1"]
        .into_iter()
        .filter(|n| !asked.iter().any(|a| a == n))
        .map(str::to_owned)
        .collect();
    want.sort();
    assert!(!want.is_empty(), "some source not asked: {asked:?}");
    assert_eq!(released, want, "each source not asked, once");
    // A second publish lets nobody go again.
    let before = link.sent().len();
    let next = GateCommit {
        generation: 8,
        ..commit
    };
    assert_eq!(gate.confirm(&next, LONG), GateVerdict::Enough);
    gate.swapped(&next);
    assert!(
        link.sent()[before..].iter().all(|(_, r)| !r.release),
        "{:?}",
        &link.sent()[before..]
    );
}

// docs/specs/ebs-accept EA-vii: an `ebs` shard has no bucket copy, so a gate
// in observe mode still answers by its round, and what a take copied from is
// released only after a round that found the commit enough.
#[test]
fn an_observing_gate_on_node_disks_enforces_and_releases_nothing_after_a_short_round() {
    for mode in [Mode::Observe, Mode::Off] {
        observing_gate_short(mode);
    }
}

fn observing_gate_short(mode: Mode) {
    let link = Scripted::new(Box::new(|_, _| Err(crate::copy_gate::LinkError::Lost)));
    let (gates, _) = gates(fleet(), &link, mode);
    let keeper = Arc::new(Keeper {
        own: Mutex::default(),
        taken: Mutex::default(),
        refuse: None,
        dropped: Mutex::default(),
    });
    assert!(gates.set_own_keep(keeper as Arc<dyn OwnKeep>));
    assert!(gates.set_index_on_disks(Box::new(|_, _| Some(true))));
    assert!(gates.set_on_disks_store(Arc::new(oss_blob::Emulator::new(1 << 20, 1))));
    let seed = gates.keep_taken(&AT, (&register(), 7), Some("b2")).unwrap();
    gates.seed_taken(&AT, seed);
    let gate = gates.for_shard("logs", "u1", 0);
    let entries = entries(&["_0.cfs", "_0.si", "_1.cfs"]);
    let commit = GateCommit {
        term: 3,
        generation: 7,
        entries: &entries,
        source: Some(&Directory),
        claim: false,
    };
    assert_eq!(
        gate.confirm(&commit, LONG),
        GateVerdict::Short,
        "no copy confirmed: observe does not let it through"
    );
    // Even if its swap were reported, nobody is let go of.
    let before = link.sent().len();
    gate.swapped(&commit);
    assert!(
        link.sent()[before..].iter().all(|(_, r)| !r.release),
        "nothing released after a short round"
    );
}

/// Keeps commit `(term, generation)` through `gate` as the writer would.
fn publish_at(gate: &ShardGate, (term, generation): (u64, u64)) -> GateVerdict {
    let entries = entries(&["_0.cfs", "_1.cfs"]);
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

// docs/specs/metadata-on-state AC-44
#[test]
fn a_retake_never_lets_go_of_the_set_a_take_kept_the_published_commit_at() {
    let (gates, keeper) = rig(fleet(), None);
    // The first publish after a take goes over the taken key's generation
    // at a newer term: the taken set holds the published commit.
    let seed = gates.keep_taken(&AT, (&register(), 7), None).unwrap();
    gates.seed_taken(&AT, seed);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(publish_at(&gate, (3, 7)), GateVerdict::Enough);
    assert!(keeper.dropped.lock().unwrap().is_empty(), "the seed went");
    // Taken again at the same key: the own set at 3 can never publish.
    let seed = gates.keep_taken(&AT, (&register(), 7), None).unwrap();
    gates.seed_taken(&AT, seed);
    assert_eq!(publish_at(&gate, (4, 7)), GateVerdict::Enough);
    assert_eq!(*keeper.dropped.lock().unwrap(), [(3, 7)]);
    // An own set at the key a take joined holds the published commit too.
    let (gates, keeper) = rig(fleet(), None);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(publish_at(&gate, (2, 7)), GateVerdict::Enough);
    let seed = gates.keep_taken(&AT, (&register(), 7), None).unwrap();
    gates.seed_taken(&AT, seed);
    assert_eq!(publish_at(&gate, (3, 7)), GateVerdict::Enough);
    assert!(
        keeper.dropped.lock().unwrap().is_empty(),
        "the taken key went"
    );
}

// docs/specs/metadata-on-state AC-51
#[test]
fn a_takes_claim_is_asked_as_a_claim_of_every_holder_and_the_next_commit_is_not() {
    let (gates, keeper, link) = linked(fleet(), None);
    let seed = gates.keep_taken(&AT, (&register(), 7), None).unwrap();
    gates.seed_taken(&AT, seed);
    let gate = gates.for_shard("logs", "u1", 0);
    // The claim: the register's commit under the taker's term 3.
    let claimed = entries(&["_0.cfs", "_0.si"]);
    let claim = GateCommit {
        term: 3,
        generation: 7,
        entries: &claimed,
        source: Some(&Directory),
        claim: true,
    };
    assert_eq!(gate.confirm(&claim, LONG), GateVerdict::Enough);
    {
        let own = keeper.own.lock().unwrap();
        assert!(own[0].claim, "the writer's own copy");
        assert_eq!((own[0].base, own[0].files.len()), (Some((2, 7)), 0));
    }
    let sent = link.sent();
    assert!(!sent.is_empty());
    assert!(sent.iter().all(|(_, ask)| ask.claim && ask.term == 3));
    gate.swapped(&claim);
    // The first commit over the claim is an ordinary one, over 8.
    let next = entries(&["_0.cfs", "_0.si", "_1.cfs"]);
    let commit = GateCommit {
        term: 3,
        generation: 8,
        entries: &next,
        source: Some(&Directory),
        claim: false,
    };
    assert_eq!(gate.confirm(&commit, LONG), GateVerdict::Enough);
    assert!(!keeper.own.lock().unwrap()[1].claim);
    let after = link.sent();
    assert!(after[sent.len()..].iter().all(|(_, ask)| !ask.claim));
}
