//! docs/specs/ebs-copy-confirm AC-30 to AC-33: the node's gate over
//! hand-built leases and a scripted link that records every request.

// ARITH: test sizes and counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_cluster::copies::CopyRule;
use oss_cluster::placement::ROLE_SEARCH;
use oss_format::{ManifestEntry, NodeLease};
use oss_transport::actions::copy_confirm::{
    CopyConfirmRequest, CopyConfirmResponse, CopyFile, Refusal,
};
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use super::plan::{Remembered, Send as Plan, plan};
use super::{
    BACKOFF_FIRST, BACKOFF_MOST, ConfirmLink, CopyGates, GateConfig, LinkError, MAX_IN_FLIGHT,
    Mode, ShardGate, Slots,
};
use crate::push_link::Leases;

const NOW: i64 = 1_000_000;
const LONG: Duration = Duration::from_secs(10);

fn lease(node: &str, ephemeral: &str, zone: &str) -> NodeLease {
    let mut lease = NodeLease::new(node, ephemeral, "127.0.0.1:9300", NOW + 60_000);
    lease.set_zone(Some(zone.to_owned()));
    lease.set_roles([ROLE_SEARCH.to_owned()]);
    lease
}

struct Fixed(Mutex<Arc<[NodeLease]>>);

impl Leases for Fixed {
    fn current(&self) -> Arc<[NodeLease]> {
        Arc::clone(&self.0.lock().expect("leases"))
    }
}

type Answer =
    dyn Fn(&NodeLease, &CopyConfirmRequest) -> Result<CopyConfirmResponse, LinkError> + Send + Sync;

/// A link that answers by `answer` and records every request.
struct Scripted {
    answer: Box<Answer>,
    sent: Mutex<Vec<(String, CopyConfirmRequest)>>,
    deadlines: Mutex<Vec<(String, Instant)>>,
    now: AtomicUsize,
    most: AtomicUsize,
}

impl Scripted {
    fn new(answer: Box<Answer>) -> Arc<Self> {
        Arc::new(Self {
            answer,
            sent: Mutex::default(),
            deadlines: Mutex::default(),
            now: AtomicUsize::new(0),
            most: AtomicUsize::new(0),
        })
    }

    /// Confirms with each holder's own process.
    fn confirming() -> Arc<Self> {
        Self::new(Box::new(|lease, _| {
            Ok(CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            })
        }))
    }

    fn sent(&self) -> Vec<(String, CopyConfirmRequest)> {
        self.sent.lock().expect("sent").clone()
    }

    /// Each call's holder and the deadline it was given, in order.
    fn deadlines(&self) -> Vec<(String, Instant)> {
        self.deadlines.lock().expect("deadlines").clone()
    }

    fn nodes(&self) -> Vec<String> {
        self.sent().into_iter().map(|(n, _)| n).collect()
    }
}

impl ConfirmLink for Scripted {
    fn confirm(
        &self,
        holder: &NodeLease,
        request: &CopyConfirmRequest,
        deadline: Instant,
    ) -> Result<CopyConfirmResponse, LinkError> {
        self.deadlines
            .lock()
            .expect("deadlines")
            .push((holder.node_id.clone(), deadline));
        let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
        self.most.fetch_max(now, Ordering::SeqCst);
        self.sent
            .lock()
            .expect("sent")
            .push((holder.node_id.clone(), request.clone()));
        let answer = (self.answer)(holder, request);
        self.now.fetch_sub(1, Ordering::SeqCst);
        answer
    }
}

fn fleet() -> Vec<NodeLease> {
    vec![
        lease("w", "e-w", "a"),
        lease("a1", "e-a1", "a"),
        lease("b1", "e-b1", "b"),
        lease("b2", "e-b2", "b"),
        lease("c1", "e-c1", "c"),
    ]
}

fn gates(leases: Vec<NodeLease>, link: &Arc<Scripted>, mode: Mode) -> (Arc<CopyGates>, Arc<Fixed>) {
    let leases = Arc::new(Fixed(Mutex::new(leases.into())));
    let config = GateConfig {
        mode,
        rule: CopyRule::new(2, 2).expect("rule"),
        deadline: LONG,
        rate: 0,
        spare: 0,
    };
    let gates = CopyGates::with_clock(
        "w",
        "",
        Arc::clone(&leases) as Arc<dyn Leases>,
        Arc::clone(link) as Arc<dyn ConfirmLink>,
        config,
        Box::new(|| NOW),
    );
    (gates, leases)
}

fn gate(link: &Arc<Scripted>, mode: Mode) -> Arc<ShardGate> {
    gates(fleet(), link, mode).0.for_shard("logs", "u1", 0)
}

fn entries(names: &[&'static str]) -> Vec<ManifestEntry<'static>> {
    names
        .iter()
        .map(|name| ManifestEntry {
            name,
            location: "t=3".to_owned(),
            length: 10,
        })
        .collect()
}

fn ask(gate: &ShardGate, generation: u64, names: &[&'static str]) -> GateVerdict {
    let entries = entries(names);
    gate.confirm(
        &GateCommit {
            term: 3,
            generation,
            entries: &entries,
            source: None,
            claim: false,
        },
        LONG,
    )
}

fn file(name: &str) -> CopyFile {
    CopyFile {
        key: format!("k/{name}"),
        offset: 0,
        len: 10,
    }
}

// docs/specs/ebs-copy-confirm AC-30
#[test]
fn ac30_the_rules_holders_get_every_extent_at_the_commits_key() {
    let link = Scripted::confirming();
    let gate = gate(&link, Mode::Enforce);
    assert_eq!(ask(&gate, 10, &["_0.cfs", "_0.si"]), GateVerdict::Enough);
    let sent = link.sent();
    assert_eq!(sent.len(), 1, "one holder in another zone: {sent:?}");
    let (node, request) = &sent[0];
    assert!(node == "b1" || node == "b2" || node == "c1", "{node}");
    assert_eq!(
        (request.term, request.generation, request.base),
        (3, 10, None)
    );
    assert_eq!(request.index_uuid, "u1");
    assert_eq!(request.files.len(), 2);
    assert!(
        request
            .files
            .iter()
            .all(|f| f.key.ends_with("t=3/_0.cfs") || f.key.ends_with("t=3/_0.si"))
    );
}

// docs/specs/ebs-copy-confirm AC-30
#[test]
fn ac30_an_unknown_process_counts_nothing_and_a_stale_answer_ends_the_gate() {
    let other = Scripted::new(Box::new(|_, _| {
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: "someone-else".to_owned(),
        })
    }));
    let unknown = gate(&other, Mode::Enforce);
    assert_eq!(ask(&unknown, 10, &["_0.cfs"]), GateVerdict::Short);
    // Treated as a refusal: it cools down, so the next commit asks it later.
    assert!(
        unknown
            .state()
            .cooling
            .iter()
            .any(|(n, _)| *n == other.nodes()[0]),
        "{:?}",
        other.nodes()
    );
    let stale = Scripted::new(Box::new(|_, _| {
        Ok(CopyConfirmResponse::Refused(Refusal::Stale))
    }));
    assert_eq!(
        ask(&gate(&stale, Mode::Enforce), 10, &["_0.cfs"]),
        GateVerdict::Stale
    );
    // A failed copy (a GET, a disk) is that holder's: another is asked,
    // and the failed one cools down.
    let failed_once: Arc<Mutex<Option<String>>> = Arc::default();
    let first = Arc::clone(&failed_once);
    let failed = Scripted::new(Box::new(move |lease, _| {
        let mut first = first.lock().expect("first");
        if first.get_or_insert_with(|| lease.node_id.clone()) == &lease.node_id {
            return Ok(CopyConfirmResponse::Refused(Refusal::CopyFailed));
        }
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        })
    }));
    let after_failure = gate(&failed, Mode::Enforce);
    assert_eq!(ask(&after_failure, 10, &["_0.cfs"]), GateVerdict::Enough);
    assert_eq!(failed.sent().len(), 2, "a substitute");
    let failing = failed_once.lock().expect("failing").clone();
    assert!(
        after_failure
            .state()
            .cooling
            .iter()
            .any(|(n, _)| Some(n) == failing.as_ref())
    );
}

// docs/specs/ebs-copy-confirm AC-30
#[test]
fn ac30_parts_confirmed_by_two_processes_are_resent_whole_once_then_count_nothing() {
    let calls = AtomicUsize::new(0);
    let link = Scripted::new(Box::new(move |lease, _| {
        let n = calls.fetch_add(1, Ordering::SeqCst);
        let ephemeral_id = if n.is_multiple_of(2) {
            lease.ephemeral_id.clone()
        } else {
            format!("{}-old", lease.ephemeral_id)
        };
        Ok(CopyConfirmResponse::Confirmed { ephemeral_id })
    }));
    let gate = gate(&link, Mode::Enforce);
    // 300 files: two parts.
    let names: Vec<&'static str> = (0..300)
        .map(|i| &*Box::leak(format!("_{i}.cfs").into_boxed_str()))
        .collect();
    assert_eq!(ask(&gate, 10, &names), GateVerdict::Short);
    let first = link.sent()[0].0.clone();
    let to_first = link.nodes().iter().filter(|n| **n == first).count();
    assert_eq!(to_first, 4, "two parts, then the whole list once more");
    assert!(gate.gates.stats.resent_whole.load(Ordering::Relaxed) >= 1);
}

// docs/specs/ebs-copy-confirm AC-31
#[test]
fn ac31_a_refusing_holder_is_replaced_and_cools_down() {
    let refuser: Arc<Mutex<Option<String>>> = Arc::default();
    let seen = Arc::clone(&refuser);
    let link = Scripted::new(Box::new(move |lease, _| {
        let mut first = seen.lock().expect("first");
        let refuse = first.get_or_insert_with(|| lease.node_id.clone()) == &lease.node_id;
        if refuse {
            Ok(CopyConfirmResponse::Refused(Refusal::NoRoom))
        } else {
            Ok(CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            })
        }
    }));
    let gate = gate(&link, Mode::Enforce);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    let nodes = link.nodes();
    assert_eq!(nodes.len(), 2, "{nodes:?}");
    assert_ne!(nodes[0], nodes[1], "a substitute in the second round");
    assert_eq!(gate.gates.stats.substitutes.load(Ordering::Relaxed), 1);
    assert_eq!(ask(&gate, 11, &["_0.cfs"]), GateVerdict::Enough);
    let next = link.nodes();
    assert_eq!(next.len(), 3);
    assert_eq!(next[2], nodes[1], "the refuser cools down: not asked first");
}

// docs/specs/ebs-copy-confirm AC-31
#[test]
fn ac31_a_fleet_that_cannot_meet_the_rule_is_not_ready() {
    let link = Scripted::confirming();
    let one_zone = vec![lease("w", "e-w", "a"), lease("a1", "e-a1", "a")];
    let gate = gates(one_zone, &link, Mode::Enforce)
        .0
        .for_shard("logs", "u1", 0);
    assert!(!gate.ready());
    assert!(link.sent().is_empty());
    assert_eq!(gate.gates.stats.infeasible.load(Ordering::Relaxed), 1);
    let observing = gates(vec![lease("w", "e-w", "a")], &link, Mode::Observe)
        .0
        .for_shard("logs", "u1", 0);
    assert!(observing.ready(), "observe never holds a publish back");
}

// docs/specs/ebs-copy-confirm AC-31
#[test]
fn ac31_a_short_backs_the_shard_off_doubling_and_enough_resets_it() {
    let link = Scripted::new(Box::new(|_, _| {
        Ok(CopyConfirmResponse::Refused(Refusal::Busy))
    }));
    let gate = gate(&link, Mode::Enforce);
    assert!(gate.ready());
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Short);
    assert!(!gate.ready(), "backing off");
    assert_eq!(gate.state().backoff.map(|(_, w)| w), Some(BACKOFF_FIRST));
    for _ in 0..8 {
        gate.settle(GateVerdict::Short);
    }
    assert_eq!(gate.state().backoff.map(|(_, w)| w), Some(BACKOFF_MOST));
    gate.settle(GateVerdict::Stale);
    assert_eq!(gate.state().backoff.map(|(_, w)| w), Some(BACKOFF_MOST));
    gate.settle(GateVerdict::Enough);
    assert!(gate.state().backoff.is_none());
}

// docs/specs/ebs-copy-confirm AC-33
#[test]
fn ac33_observe_asks_and_counts_and_publishes_anyway() {
    let link = Scripted::new(Box::new(|_, _| {
        Ok(CopyConfirmResponse::Refused(Refusal::Off))
    }));
    let gate = gate(&link, Mode::Observe);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    assert!(!link.sent().is_empty(), "holders were asked");
    let stats = gate.gates.stats();
    assert_eq!(stats.short.load(Ordering::Relaxed), 1);
    assert_eq!(stats.observed_short.load(Ordering::Relaxed), 1);
}

// docs/specs/ebs-copy-confirm AC-33
#[test]
fn ac33_calls_in_flight_are_bounded_and_a_late_slot_is_busy() {
    let slots = Slots::default();
    let soon = Instant::now() + Duration::from_millis(20);
    let held: Vec<_> = (0..MAX_IN_FLIGHT)
        .map(|_| slots.take(soon).expect("slot"))
        .collect();
    assert_eq!(slots.used(), MAX_IN_FLIGHT);
    assert!(
        slots.take(soon).is_none(),
        "none frees up before the deadline"
    );
    drop(held);
    assert_eq!(slots.used(), 0);
    // A holder whose call cannot start in time is refused.
    let link = Scripted::confirming();
    let gate = gate(&link, Mode::Enforce);
    let full: Vec<_> = (0..MAX_IN_FLIGHT)
        .map(|_| gate.gates.slots.take(soon).expect("slot"))
        .collect();
    let entries = entries(&["_0.cfs"]);
    let verdict = gate.confirm(
        &GateCommit {
            term: 3,
            generation: 10,
            entries: &entries,
            source: None,
            claim: false,
        },
        Duration::from_millis(20),
    );
    assert_eq!(verdict, GateVerdict::Short);
    assert!(link.sent().is_empty());
    drop(full);
    assert_eq!(link.most.load(Ordering::SeqCst), 0);
}

// docs/specs/ebs-copy-confirm AC-31
#[test]
fn ac31_the_ranking_widens_when_its_cut_spans_too_few_zones() {
    let link = Scripted::confirming();
    // Forty nodes in the writer's zone and one elsewhere.
    let mut fleet: Vec<NodeLease> = (0..40)
        .map(|i| lease(&format!("a{i}"), &format!("e-a{i}"), "a"))
        .collect();
    fleet.push(lease("w", "e-w", "a"));
    fleet.push(lease("b1", "e-b1", "b"));
    // A shard whose first eight ranked nodes are all in the writer's zone.
    let others: Vec<NodeLease> = fleet.iter().filter(|l| l.node_id != "w").cloned().collect();
    let shard = (0..1_000)
        .find(|&n| {
            let key = oss_cluster::placement::ShardKey::new("logs", n);
            !oss_cluster::placement::readers_for(key, others.iter(), ROLE_SEARCH, 8).contains(&"b1")
        })
        .and_then(|n| u32::try_from(n).ok())
        .expect("such a shard");
    let gate = gates(fleet, &link, Mode::Enforce)
        .0
        .for_shard("logs", "u1", shard);
    assert!(gate.ready(), "the one node in another zone is found");
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    assert_eq!(link.nodes(), vec!["b1".to_owned()]);
}

// docs/specs/ebs-copy-confirm AC-33
#[test]
fn ac33_a_holder_skipped_for_want_of_a_slot_does_not_cool_down() {
    let link = Scripted::confirming();
    let gate = gate(&link, Mode::Enforce);
    let soon = Instant::now() + Duration::from_millis(20);
    let full: Vec<_> = (0..MAX_IN_FLIGHT)
        .map(|_| gate.gates.slots.take(soon).expect("slot"))
        .collect();
    let entries = entries(&["_0.cfs"]);
    let commit = GateCommit {
        term: 3,
        generation: 10,
        entries: &entries,
        source: None,
        claim: false,
    };
    assert_eq!(
        gate.confirm(&commit, Duration::from_millis(20)),
        GateVerdict::Short
    );
    drop(full);
    assert!(gate.state().cooling.is_empty());
    assert!(gate.gates.stats.busy.load(Ordering::Relaxed) >= 1);
}

mod ask_self;
mod flags;
mod increments;
mod own_keep;
mod release;
mod rules;
mod shorts;
mod sources;
mod spares;
mod taken;
mod window;
mod wire;

// docs/specs/ebs-disk-weights AC-7
#[test]
fn when_only_flood_stage_nodes_meet_the_zones_the_gate_is_short_and_asks_none() {
    let link = Scripted::confirming();
    let mut leases = fleet();
    for lease in &mut leases {
        if lease.zone() != Some("a") {
            lease.disk = oss_format::DiskClass::Flood;
        }
    }
    let gate = gates(leases, &link, Mode::Enforce)
        .0
        .for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Short);
    // a1 shares the writer's zone; no flood-stage node is asked.
    let asked = link.nodes();
    assert!(asked.contains(&"a1".to_owned()), "{asked:?}");
    assert!(asked.iter().all(|n| n == "a1"), "{asked:?}");
}
