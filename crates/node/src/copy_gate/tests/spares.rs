//! docs/specs/ebs-recopy-time AC-8: a warm spare is asked in the same round
//! as the holders the rule counts, in a zone they and the writer do not
//! span; it changes no verdict and adds no latency, it is not released
//! after the commit it was asked for, and with spare 0 nothing changes.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use oss_transport::actions::copy_confirm::{CopyConfirmResponse, Refusal};
use oss_writer::publish::{CopyGate, GateCommit, GateVerdict};

use super::{Mode, Scripted, ask, fleet, gates};

/// The spare shard 0 of `logs` gets over `fleet()`: the one node in zone c,
/// the zone neither the writer (a) nor the counted holder (b1) spans.
const SPARE: &str = "c1";

/// Holders the gates asked, in the order asked, without releases.
fn asked(link: &Scripted) -> Vec<String> {
    link.sent()
        .into_iter()
        .filter(|(_, r)| !r.release)
        .map(|(n, _)| n)
        .collect()
}

fn with_spare(link: &Arc<Scripted>, spare: usize) -> Arc<super::ShardGate> {
    let (gates, _) = gates(fleet(), link, Mode::Enforce);
    let mut config = gates.config();
    config.spare = spare;
    gates.set_config(config);
    gates.for_shard("logs", "u1", 0)
}

/// Waits until `link` has seen `n` asks.
fn until_asked(link: &Scripted, n: usize) {
    let until = Instant::now() + Duration::from_secs(10);
    while asked(link).len() < n {
        assert!(Instant::now() < until, "{:?}", asked(link));
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn spare_zero_asks_only_the_holders_the_rule_counts() {
    let link = Scripted::confirming();
    let gate = with_spare(&link, 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(asked(&link).len(), 1, "{:?}", asked(&link));
}

#[test]
fn a_spare_is_asked_in_a_zone_the_counted_holders_do_not_span() {
    let link = Scripted::confirming();
    let gate = with_spare(&link, 1);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    until_asked(&link, 2);
    let nodes = asked(&link);
    let zone = |n: &str| n.chars().next().unwrap();
    // The writer is in zone a; the counted holder and the spare each in
    // one of b and c, never the same.
    assert_ne!(zone(&nodes[0]), zone(&nodes[1]), "{nodes:?}");
    assert!(nodes.iter().all(|n| zone(n) != 'a'), "{nodes:?}");
    assert_eq!(gate.gates.stats().spares.load(Ordering::Relaxed), 1);
    assert!(gate.gates.stats_json().contains(r#""spares":1,"#));
}

#[test]
fn the_spare_count_follows_the_register_and_keeps_what_it_refuses() {
    let link = Scripted::confirming();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let read = |value: &str| {
        let register: std::collections::BTreeMap<String, String> =
            [("serverless.copies.spare".to_owned(), value.to_owned())].into();
        gates.config().followed(&register).spare
    };
    assert_eq!(gates.config().spare, 0);
    assert_eq!(read("2"), 2);
    assert_eq!(
        read("3"),
        0,
        "above the bound: refused, the one in force kept"
    );
}

#[test]
fn a_stalled_or_refusing_spare_adds_no_latency_and_changes_no_verdict() {
    // The counted holder (b1, first in the shard's ranking) answers at
    // once; the spare (c1, the free zone) stalls until let go, then refuses.
    let gate_open = Arc::new((Mutex::new(false), Condvar::new()));
    let g = Arc::clone(&gate_open);
    let link = Scripted::new(Box::new(move |lease, _| {
        if lease.node_id != SPARE {
            return Ok(CopyConfirmResponse::Confirmed {
                ephemeral_id: lease.ephemeral_id.clone(),
            });
        }
        let (open, cv) = &*g;
        let mut open = open.lock().unwrap();
        while !*open {
            open = cv.wait(open).unwrap();
        }
        Ok(CopyConfirmResponse::Refused(Refusal::NoRoom))
    }));
    let gate = with_spare(&link, 1);
    let began = Instant::now();
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    assert!(
        began.elapsed() < Duration::from_secs(2),
        "{:?}",
        began.elapsed()
    );
    until_asked(&link, 2);
    // While the shard's one spare is out, the next commit asks no other
    // and not it again.
    assert!(
        asked(&link).iter().any(|n| n == SPARE),
        "{:?}",
        asked(&link)
    );
    let spare = SPARE.to_owned();
    assert_eq!(ask(&gate, 11, &["_0.cfs", "_1.cfs"]), GateVerdict::Enough);
    assert_eq!(
        ask(&gate, 12, &["_0.cfs", "_1.cfs", "_2.cfs"]),
        GateVerdict::Enough
    );
    assert_eq!(gate.gates.stats().spares.load(Ordering::Relaxed), 1);
    assert_eq!(gate.state().spares.len(), 1);
    assert_eq!(gate.gates.slots.used(), 0, "a spare takes no call slot");
    assert_eq!(
        asked(&link).iter().filter(|n| **n == spare).count(),
        1,
        "{:?}",
        asked(&link)
    );
    let (open, cv) = &*gate_open;
    *open.lock().unwrap() = true;
    cv.notify_all();
    // Its refusal cools it down, as any holder's.
    let until = Instant::now() + Duration::from_secs(10);
    while !gate.state().cooling.iter().any(|(n, _)| *n == spare) {
        assert!(Instant::now() < until, "the spare never cooled");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_spare_that_confirmed_is_not_released_and_is_sent_only_what_it_lacks() {
    // Every ask confirms at once, but the spare's (c1) for generation 12
    // stalls until let go.
    let held = Arc::new((Mutex::new(false), Condvar::new()));
    let h = Arc::clone(&held);
    let link = Scripted::new(Box::new(move |lease, request| {
        if lease.node_id == SPARE && !request.release && request.generation == 12 {
            let (open, cv) = &*h;
            let mut open = open.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
        }
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        })
    }));
    let gate = with_spare(&link, 1);
    let swapped = |generation| {
        gate.swapped(&GateCommit {
            term: 3,
            generation,
            entries: &super::entries(&["_0.cfs"]),
            source: None,
            claim: false,
        });
    };
    let settled = || {
        let until = Instant::now() + Duration::from_secs(10);
        while !gate.state().spares.is_empty() {
            assert!(Instant::now() < until, "the spare's ask never ended");
            std::thread::sleep(Duration::from_millis(2));
        }
    };
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    settled();
    assert!(
        asked(&link).iter().any(|n| n == SPARE),
        "{:?}",
        asked(&link)
    );
    let spare = SPARE.to_owned();
    swapped(10);
    // The next commit sends the spare only the extent it adds.
    assert_eq!(ask(&gate, 11, &["_0.cfs", "_1.cfs"]), GateVerdict::Enough);
    settled();
    let to_spare: Vec<_> = link
        .sent()
        .into_iter()
        .filter(|(n, r)| *n == spare && r.generation == 11)
        .collect();
    assert_eq!(to_spare.len(), 1, "{to_spare:?}");
    assert_eq!(to_spare[0].1.base, Some((3, 10)));
    assert_eq!(to_spare[0].1.files.len(), 1);
    swapped(11);
    // A spare asked for a commit and still copying it when it is swapped
    // is asked, so not told to let go.
    assert_eq!(ask(&gate, 12, &["_0.cfs", "_1.cfs"]), GateVerdict::Enough);
    swapped(12);
    let (open, cv) = &*held;
    *open.lock().unwrap() = true;
    cv.notify_all();
    settled();
    assert!(
        link.sent().iter().all(|(_, r)| !r.release),
        "{:?}",
        link.sent()
    );
}

#[test]
fn spares_out_across_the_node_stay_within_its_budget() {
    let open = Arc::new((Mutex::new(false), Condvar::new()));
    let o = Arc::clone(&open);
    let link = Scripted::new(Box::new(move |lease, _| {
        if lease.node_id == SPARE {
            let (open, cv) = &*o;
            let mut open = open.lock().unwrap();
            while !*open {
                open = cv.wait(open).unwrap();
            }
        }
        Ok(CopyConfirmResponse::Confirmed {
            ephemeral_id: lease.ephemeral_id.clone(),
        })
    }));
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let mut config = gates.config();
    // One spare, `SPARE`, whose ask stalls: a second spare would answer at
    // once, and while its ask is out it can hold the last of the budget,
    // which the next shard's stalled spare is then skipped for.
    config.spare = 1;
    gates.set_config(config);
    let budget = super::super::spare::SPARES_IN_FLIGHT;
    let shards: Vec<_> = (0..budget + 8)
        // One shard's gates, so each asks the same holders.
        .map(|_| gates.for_shard("logs", "u1", 0))
        .collect();
    for gate in &shards {
        assert_eq!(ask(gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    }
    // The stalled spares hold the budget; the rest were skipped.
    let out = gates.spares_out.load(Ordering::SeqCst);
    assert_eq!(out, budget);
    assert!(
        link.most.load(Ordering::SeqCst) <= budget + 1,
        "one counted ask besides"
    );
    assert!(gates.stats().spares_skipped.load(Ordering::Relaxed) > 0);
    let (flag, cv) = &*open;
    *flag.lock().unwrap() = true;
    cv.notify_all();
    let until = Instant::now() + Duration::from_secs(10);
    while gates.spares_out.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < until, "spares never ended");
        std::thread::sleep(Duration::from_millis(2));
    }
}

#[test]
fn a_late_answer_never_replaces_what_a_newer_commit_remembered() {
    let link = Scripted::confirming();
    let gate = with_spare(&link, 1);
    let held = |generation| super::super::plan::Remembered {
        key: (3, generation),
        ephemeral: "e-c1".to_owned(),
        files: Arc::from(Vec::new()),
    };
    gate.remember("c1", held(11));
    gate.remember("c1", held(10));
    let state = gate.state();
    let kept: Vec<_> = state.remembered.iter().filter(|(n, _)| n == "c1").collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].1.key, (3, 11));
}

#[test]
fn an_indexs_own_spare_count_wins_over_the_clusters() {
    let link = Scripted::confirming();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let mut config = gates.config();
    config.spare = 1;
    gates.set_config(config);
    // Index `logs` sets 0; `metrics` sets nothing; another uuid is a miss.
    assert!(
        gates.set_index_spares(Box::new(|index, uuid| match (index, uuid) {
            ("logs", "u1") => Some(0),
            _ => None,
        }))
    );
    assert_eq!(
        ask(&gates.for_shard("logs", "u1", 0), 10, &["_0.cfs"]),
        GateVerdict::Enough
    );
    // Spares are counted when their thread starts, before the round ends.
    assert_eq!(gates.stats().spares.load(Ordering::Relaxed), 0);
    assert_eq!(
        ask(&gates.for_shard("logs", "u2", 0), 10, &["_0.cfs"]),
        GateVerdict::Enough
    );
    assert_eq!(gates.stats().spares.load(Ordering::Relaxed), 1);
    assert_eq!(
        ask(&gates.for_shard("metrics", "u3", 0), 10, &["_0.cfs"]),
        GateVerdict::Enough
    );
    assert_eq!(gates.stats().spares.load(Ordering::Relaxed), 2);
}

#[test]
fn an_index_raising_the_spare_count_keeps_every_holder_remembered() {
    let link = Scripted::confirming();
    let (gates, _) = gates(fleet(), &link, Mode::Enforce);
    let mut config = gates.config();
    // One counted holder; the cluster asks no spare, the index two.
    config.rule = oss_cluster::copies::CopyRule::new(2, 1).expect("rule");
    gates.set_config(config);
    assert!(gates.set_index_spares(Box::new(|_, _| Some(2))));
    let gate = gates.for_shard("logs", "u1", 0);
    assert_eq!(ask(&gate, 10, &["_0.cfs"]), GateVerdict::Enough);
    until_asked(&link, 3);
    let until = Instant::now() + Duration::from_secs(10);
    while !gate.spares_out().is_empty() {
        assert!(Instant::now() < until, "spares never answered");
        std::thread::sleep(Duration::from_millis(2));
    }
    // The counted holder and both spares: a bound sized by the cluster's
    // count would have dropped the oldest, the counted holder.
    assert_eq!(gate.state().remembered.len(), 3, "{:?}", asked(&link));
}
