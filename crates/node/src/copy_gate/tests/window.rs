//! docs/specs/ebs-confirm-timeout AC-1 to AC-6 and AC-9: how long the gate
//! waits for each holder, read from the deadline each call is given.

// ARITH: test sizes and times are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use oss_cluster::copies::WriterCopy;

use super::*;
use crate::copy_gate::CAP;

const MIB: u64 = 1 << 20;
const TIMEOUT: Duration = Duration::from_secs(1);
const BUDGET: Duration = Duration::from_secs(300);

/// Gates over the test fleet with `copies` copies in as many zones, the
/// round timeout [`TIMEOUT`] and the holders' pace `rate`.
fn paced(link: &Arc<Scripted>, copies: usize, rate: u64) -> (Arc<CopyGates>, Arc<Fixed>) {
    let (gates, leases) = gates(fleet(), link, Mode::Enforce);
    gates.set_config(GateConfig {
        mode: Mode::Enforce,
        rule: CopyRule::new(copies, copies).expect("rule"),
        deadline: TIMEOUT,
        rate,
        spare: 0,
    });
    (gates, leases)
}

/// Files of these names and lengths.
fn sized(files: &[(&'static str, u64)]) -> Vec<ManifestEntry<'static>> {
    files
        .iter()
        .map(|(name, length)| ManifestEntry {
            name,
            location: "t=3".to_owned(),
            length: *length,
        })
        .collect()
}

/// Confirms `files` at `generation` within `budget`, returning the verdict
/// and the instants just before and after.
fn timed(
    gate: &ShardGate,
    generation: u64,
    files: &[(&'static str, u64)],
    budget: Duration,
) -> (GateVerdict, Instant, Instant) {
    let entries = sized(files);
    let before = Instant::now();
    let verdict = gate.confirm(
        &GateCommit {
            term: 3,
            generation,
            entries: &entries,
            source: None,
            claim: false,
        },
        budget,
    );
    (verdict, before, Instant::now())
}

/// Asserts `at` lies `after` past some instant between `before` and
/// `until`.
fn within(at: Instant, before: Instant, until: Instant, after: Duration) {
    assert!(
        at >= before + after && at <= until + after,
        "{:?} not {after:?} after the call",
        at.saturating_duration_since(before)
    );
}

// docs/specs/ebs-confirm-timeout AC-1, AC-3
#[test]
fn each_holder_waits_the_timeout_plus_its_own_bytes_at_the_pace_within_the_cap() {
    let link = Scripted::confirming();
    let (gates, leases) = paced(&link, 3, MIB);
    let gate = gates.for_shard("logs", "u1", 0);
    let (verdict, before, until) = timed(&gate, 10, &[("_0.cfs", 4 * MIB)], BUDGET);
    assert_eq!(verdict, GateVerdict::Enough);
    let first = link.deadlines();
    assert_eq!(first.len(), 2, "{first:?}");
    for (_, at) in &first {
        within(*at, before, until, TIMEOUT + Duration::from_secs(4));
    }
    // One holder restarts: it is sent the whole list, the other the delta.
    let restarted = first[0].0.clone();
    let mut fleet = fleet();
    for l in &mut fleet {
        if l.node_id == restarted {
            *l = lease(&restarted, "e-new", l.zone().unwrap_or("x"));
        }
    }
    *leases.0.lock().expect("leases") = fleet.into();
    let two = [("_0.cfs", 4 * MIB), ("_1.cfs", MIB)];
    let (verdict, before, until) = timed(&gate, 11, &two, BUDGET);
    assert_eq!(verdict, GateVerdict::Enough);
    let second = &link.deadlines()[2..];
    let of = |node: &str| second.iter().find(|(n, _)| n == node).expect("asked").1;
    let delta = second.iter().find(|(n, _)| *n != restarted).expect("other");
    within(delta.1, before, until, TIMEOUT + Duration::from_secs(1));
    assert_eq!(
        of(&restarted).duration_since(delta.1),
        Duration::from_secs(4),
        "the whole list's 4 more MiB at 1 MiB/s"
    );
    // A delta no pace copies in the cap: the cap, or the budget below it.
    let huge = [("_0.cfs", 4 * MIB), ("_1.cfs", MIB), ("_2.cfs", 1 << 40)];
    let (_, before, until) = timed(&gate, 12, &huge, BUDGET);
    for (_, at) in &link.deadlines()[4..] {
        within(*at, before, until, CAP);
    }
    let more = [
        ("_0.cfs", 4 * MIB),
        ("_1.cfs", MIB),
        ("_2.cfs", 1 << 40),
        ("_3.cfs", 1 << 40),
    ];
    let (_, before, until) = timed(&gate, 13, &more, Duration::from_secs(20));
    for (_, at) in &link.deadlines()[6..] {
        within(*at, before, until, Duration::from_secs(20));
    }
}

// docs/specs/ebs-confirm-timeout AC-2
#[test]
fn unpaced_holders_are_waited_for_the_timeout_alone() {
    let link = Scripted::confirming();
    let (gates, _) = paced(&link, 2, 0);
    let gate = gates.for_shard("logs", "u1", 0);
    let (verdict, before, until) = timed(&gate, 10, &[("_0.cfs", 1 << 40)], BUDGET);
    assert_eq!(verdict, GateVerdict::Enough);
    let deadlines = link.deadlines();
    assert_eq!(deadlines.len(), 1);
    within(deadlines[0].1, before, until, TIMEOUT);
}

// docs/specs/ebs-confirm-timeout AC-4
#[test]
fn a_whole_list_resent_after_need_whole_is_waited_for_as_a_whole_list() {
    let link = Scripted::new(Box::new(|lease, request| {
        if request.base.is_some() {
            return Ok(CopyConfirmResponse::Refused(Refusal::NeedWhole));
        }
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        })
    }));
    let (gates, _) = paced(&link, 2, MIB);
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(
        timed(&gate, 10, &[("_0.cfs", MIB)], BUDGET).0,
        GateVerdict::Enough
    );
    let two = [("_0.cfs", MIB), ("_1.cfs", 2 * MIB)];
    assert_eq!(timed(&gate, 11, &two, BUDGET).0, GateVerdict::Enough);
    let deadlines = link.deadlines();
    assert_eq!(deadlines.len(), 3, "increment refused, then the whole list");
    assert_eq!(
        deadlines[2].1.duration_since(deadlines[1].1),
        Duration::from_secs(1),
        "the whole list's 1 more MiB"
    );
}

// docs/specs/ebs-confirm-timeout AC-5
#[test]
fn a_call_waits_for_a_slot_no_longer_than_the_rounds_timeout() {
    let link = Scripted::confirming();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    gates.set_config(GateConfig {
        mode: Mode::Enforce,
        rule: CopyRule::new(2, 2).expect("rule"),
        deadline: Duration::from_millis(100),
        rate: MIB,
        spare: 0,
    });
    let gate = gates.for_shard("logs", "u1", 0);
    let far = Instant::now() + BUDGET;
    let full: Vec<_> = (0..MAX_IN_FLIGHT)
        .map(|_| gate.gates.slots.take(far).expect("slot"))
        .collect();
    let (verdict, before, until) = timed(&gate, 10, &[("_0.cfs", 30 * MIB)], BUDGET);
    drop(full);
    assert_eq!(verdict, GateVerdict::Short);
    assert!(
        until.duration_since(before) < Duration::from_secs(5),
        "waited {:?} for a slot",
        until.duration_since(before)
    );
    assert!(gate.gates.stats.busy.load(Ordering::Relaxed) >= 1);
    assert!(link.deadlines().is_empty());
}

// docs/specs/ebs-confirm-timeout AC-6
#[test]
fn a_substitute_keeps_the_first_rounds_deadlines() {
    let refuser: Arc<Mutex<Option<String>>> = Arc::default();
    let seen = Arc::clone(&refuser);
    let link = Scripted::new(Box::new(move |lease, _| {
        let mut first = seen.lock().expect("first");
        if first.get_or_insert_with(|| lease.node_id.clone()) == &lease.node_id {
            Ok(CopyConfirmResponse::Refused(Refusal::NoRoom))
        } else {
            Ok(CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            })
        }
    }));
    let (gates, _) = paced(&link, 2, MIB);
    let gate = gates.for_shard("logs", "u1", 0);
    let (verdict, before, until) = timed(&gate, 10, &[("_0.cfs", 1 << 40)], BUDGET);
    assert_eq!(verdict, GateVerdict::Enough);
    let deadlines = link.deadlines();
    assert_eq!(deadlines.len(), 2, "{deadlines:?}");
    assert_ne!(deadlines[0].0, deadlines[1].0, "a substitute");
    assert_eq!(deadlines[0].1, deadlines[1].1, "one window for the commit");
    within(deadlines[1].1, before, until, CAP);
}

// docs/specs/ebs-confirm-timeout AC-9
#[test]
fn a_drains_ask_is_extended_the_same_way_within_the_cap() {
    let link = Scripted::confirming();
    let (gates, _) = paced(&link, 2, MIB);
    let gate = gates.for_shard("logs", "u1", 0);
    let files: Arc<[CopyFile]> = vec![CopyFile {
        key: "k/_0.cfs".to_owned(),
        offset: 0,
        len: 3 * MIB,
    }]
    .into();
    let budget = Duration::from_secs(2);
    let before = Instant::now();
    gate.keep(WriterCopy::Absent, (3, 10), &files, budget);
    let until = Instant::now();
    let deadlines = link.deadlines();
    assert!(!deadlines.is_empty());
    within(
        deadlines[0].1,
        before,
        until,
        // At the bulk floor, a quarter of the pace (docs/specs/ebs-recopy-time).
        budget + Duration::from_secs(12),
    );
    let huge: Arc<[CopyFile]> = vec![CopyFile {
        key: "k/_1.cfs".to_owned(),
        offset: 0,
        len: 1 << 40,
    }]
    .into();
    let before = Instant::now();
    gate.keep(WriterCopy::Absent, (3, 11), &huge, budget);
    let until = Instant::now();
    let last = link.deadlines().pop().expect("asked").1;
    within(last, before, until, CAP);
}

// docs/specs/ebs-confirm-timeout AC-1
#[test]
fn every_part_of_a_list_is_waited_for_by_the_whole_lists_bytes() {
    let link = Scripted::confirming();
    let (gates, _) = paced(&link, 2, MIB);
    let gate = gates.for_shard("logs", "u1", 0);
    let names: Vec<&'static str> = (0..300)
        .map(|i| &*Box::leak(format!("_{i}.cfs").into_boxed_str()))
        .collect();
    let files: Vec<(&'static str, u64)> = names.iter().map(|n| (*n, MIB / 100)).collect();
    let (verdict, before, until) = timed(&gate, 10, &files, BUDGET);
    assert_eq!(verdict, GateVerdict::Enough);
    let deadlines = link.deadlines();
    assert!(
        deadlines.len() >= 2,
        "more than one part: {}",
        deadlines.len()
    );
    assert!(deadlines.iter().all(|(_, at)| *at == deadlines[0].1));
    within(
        deadlines[0].1,
        before,
        until,
        TIMEOUT + Duration::from_micros(300 * (MIB / 100) * 1_000_000 / MIB),
    );
}
