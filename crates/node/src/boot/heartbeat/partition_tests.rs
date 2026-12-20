//! Partition and propagation tests of the verdict judge (spec
//! `docs/specs/lease-heartbeat` AC-4 and AC-5): many observers, each with its
//! own membership over one store, split into sides that hear only their own.

use super::*;
use oss_cluster::lease::heartbeat::watchers;
use std::sync::atomic::AtomicU64;

/// An observer that hears only the nodes on its side: a ping across the cut
/// is lost, a peer across it cannot be asked, and a peer on this side asked
/// about a node across it hears nothing either.
struct Side(HashSet<String>);

impl Ping for Side {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        Fake::default()
            .ping(lease)
            .filter(|_| self.0.contains(&lease.node_id))
    }

    fn probe(&self, via: &NodeLease, target: &NodeLease) -> Probe {
        if !self.0.contains(&via.node_id) {
            Probe::Unreachable
        } else if self.0.contains(&target.node_id) {
            Probe::Answered
        } else {
            Probe::Silent
        }
    }
}

/// `n` nodes' memberships over one store, all renewed at the clock's start.
fn observers(n: usize) -> (Vec<Arc<Membership>>, Arc<Clock>) {
    let clock = Arc::new(Clock(AtomicI64::new(1_700_000_000_000)));
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(8 << 20, 1));
    let all = (0..n)
        .map(|i| {
            let m = Membership::new(
                Arc::clone(&store),
                "d/",
                Arc::clone(&clock) as Arc<dyn LeaseClock>,
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 256,
                    conditional_deletes: false,
                },
            )
            .expect("membership");
            m.renew(&lease(i)).expect("renew");
            Arc::new(m)
        })
        .collect();
    (all, clock)
}

/// The fleet split at `cut`: nodes below it on the small side, the rest on
/// the large one. After [`LAPSED`] each side renews only when its flag in
/// `renewing` (small, large) says the store still reaches it.
fn split(n: usize, cut: usize, renewing: [bool; 2]) -> Vec<Arc<Membership>> {
    let (all, clock) = observers(n);
    clock.pause(LAPSED);
    for (i, m) in all.iter().enumerate() {
        if renewing[usize::from(i >= cut)] {
            m.renew(&lease(i)).expect("renew");
        }
    }
    all
}

/// A judge for observer `i`, with a fixed sample salt so a run is repeatable.
fn judge(m: &Arc<Membership>, i: usize, counts: &Arc<HeartbeatCounts>) -> Judge {
    Judge {
        salt: AtomicU64::new(u64::try_from(i).expect("fits")),
        ..Judge::new(Arc::clone(m)).with_counts(Arc::clone(counts))
    }
}

fn ids(range: std::ops::Range<usize>) -> HashSet<String> {
    range.map(|i| format!("n{i}")).collect()
}

/// Each observer in `range` judges the nodes across the cut that it watches,
/// hearing only `side`; gives every verdict recorded and the counts.
fn judge_from(
    all: &[Arc<Membership>],
    range: std::ops::Range<usize>,
    side: &HashSet<String>,
) -> (Vec<String>, Arc<HeartbeatCounts>) {
    let counts = Arc::new(HeartbeatCounts::default());
    let live = live(all.len());
    let mut recorded = Vec::new();
    for i in range {
        let me = format!("n{i}");
        let m = &all[i];
        m.refresh().expect("refresh");
        let suspects: Vec<String> = live
            .iter()
            .filter(|l| !side.contains(&l.node_id) && watchers(l, &live).contains(&me))
            .map(|l| l.node_id.clone())
            .collect();
        let judge = judge(m, i, &counts);
        recorded.extend(judge.act(&Side(side.clone()), &me, &suspects, false, false));
    }
    (recorded, counts)
}

fn revoked_in(m: &Membership, range: std::ops::Range<usize>) -> usize {
    range.filter(|i| revoked(m, &format!("n{i}"))).count()
}

#[test]
fn a_partition_the_store_reaches_from_both_sides_revokes_nobody() {
    for cut in [40, 10] {
        let all = split(100, cut, [true, true]);
        let (small, large) = (ids(0..cut), ids(cut..100));
        let (from_small, counts_small) = judge_from(&all, 0..cut, &small);
        let (from_large, counts_large) = judge_from(&all, cut..100, &large);
        assert!(from_small.is_empty() && from_large.is_empty(), "cut {cut}");
        assert_eq!(revoked_in(&all[0], 0..100), 0, "cut {cut}");
        for counts in [&counts_small, &counts_large] {
            assert!(counts.count(Step::Suspect) > 0, "cut {cut}: judged");
            assert_eq!(counts.count(Step::StoreCheck), 0, "cut {cut}");
            assert_eq!(counts.count(Step::Verdict), 0, "cut {cut}");
        }
        if cut == 10 {
            assert!(
                counts_large.count(Step::HeldFresh) > 0,
                "the large side's evidence reached the witness, which held: {}",
                counts_large.json()
            );
        }
    }
}

#[test]
fn the_small_side_revokes_nobody_and_the_large_side_only_through_the_cap() {
    // 60/40 and 90/10 of 160 nodes (a cap of three a minute, also after two
    // verdicts leave 158 live), the small side
    // cut off from the store too: its leases lapse.
    let n = 160;
    for cut in [64, 16] {
        let all = split(n, cut, [false, true]);
        let (small, large) = (ids(0..cut), ids(cut..n));
        let (from_small, _) = judge_from(&all, 0..cut, &small);
        assert!(from_small.is_empty(), "cut {cut}: the small side");
        assert_eq!(revoked_in(&all[0], cut..n), 0, "cut {cut}");
        let (from_large, counts_large) = judge_from(&all, cut..n, &large);
        assert!(
            from_large.len() <= cap_per_minute(n),
            "cut {cut}: {from_large:?} past the cluster's cap"
        );
        assert!(from_large.iter().all(|id| small.contains(id)), "cut {cut}");
        assert_eq!(revoked_in(&all[cut], 0..n), from_large.len(), "cut {cut}");
        if cut == 16 {
            assert_eq!(
                from_large.len(),
                cap_per_minute(n),
                "a tenth lost reaches the cap's verdicts through the sample: {}",
                counts_large.json()
            );
        }
    }
}

#[test]
fn the_small_side_stands_down_even_when_the_large_sides_leases_lapse() {
    // The large side cut off from the small side and from the store: only
    // the stand-down keeps the small side from revoking it.
    for cut in [40, 10] {
        let all = split(100, cut, [true, false]);
        let small = ids(0..cut);
        let (from_small, counts) = judge_from(&all, 0..cut, &small);
        assert!(from_small.is_empty(), "cut {cut}: {}", counts.json());
        assert_eq!(revoked_in(&all[0], cut..100), 0, "cut {cut}");
        assert_eq!(
            counts.count(Step::StoodDown),
            counts.count(Step::DeadByEvidence),
            "cut {cut}: every observer the evidence convinced stood down"
        );
        if cut == 40 {
            assert!(counts.count(Step::DeadByEvidence) > 0, "{}", counts.json());
        }
    }
}

/// A paused observer back: it hears every node but `silent` (which the other
/// nodes still reach), and its peers say whatever `probes` says.
struct Back {
    silent: HashSet<String>,
    probes: Probe,
}

impl Ping for Back {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        Fake::default()
            .ping(lease)
            .filter(|_| !self.silent.contains(&lease.node_id))
    }

    fn probe(&self, _via: &NodeLease, target: &NodeLease) -> Probe {
        if self.silent.contains(&target.node_id) {
            self.probes
        } else {
            Probe::Answered
        }
    }
}

#[test]
fn a_paused_observer_resumes_without_a_verdict() {
    let (all, clock) = observers(30);
    let paused = &all[0];
    paused.refresh().expect("refresh");
    // Away for longer than two renewals; every other node renewed meanwhile,
    // so the copies it holds look lapsed to it.
    clock.pause(LAPSED);
    for (i, m) in all.iter().enumerate().skip(1) {
        m.renew(&lease(i)).expect("renew");
    }
    let live = live(30);
    // Every node it watches is suspect to it: it heard no ack while away.
    let suspects: Vec<String> = live
        .iter()
        .filter(|l| watchers(l, &live).contains(&"n0".to_owned()))
        .map(|l| l.node_id.clone())
        .collect();
    assert!(!suspects.is_empty());
    let silent: HashSet<String> = suspects.iter().cloned().collect();
    // Its peers reach them: the evidence clears them.
    let counts = Arc::new(HeartbeatCounts::default());
    let back = Back {
        silent: silent.clone(),
        probes: Probe::Answered,
    };
    assert!(
        judge(paused, 0, &counts)
            .act(&back, "n0", &suspects, false, false)
            .is_empty()
    );
    assert_eq!(counts.count(Step::DeadByEvidence), 0, "the others answer");
    // Its peers' answers are wrong too (say they paused with it): its held
    // copies say lapsed, and the one store read finds them renewed.
    let counts = Arc::new(HeartbeatCounts::default());
    let back = Back {
        silent,
        probes: Probe::Silent,
    };
    assert!(
        judge(paused, 0, &counts)
            .act(&back, "n0", &suspects, false, false)
            .is_empty()
    );
    assert!(counts.count(Step::StoreCheck) > 0, "{}", counts.json());
    assert_eq!(
        counts.count(Step::NotMissed),
        counts.count(Step::StoreCheck)
    );
    assert_eq!(counts.count(Step::Verdict), 0);
    assert_eq!(revoked_in(&all[1], 0..30), 0);
}

#[test]
fn a_peer_the_dead_notice_never_reached_learns_the_verdict_at_its_next_refresh() {
    let all = split(30, 1, [false, true]);
    let live = live(30);
    let ring = watchers(&live[0], &live);
    let me = ring[0].clone();
    let at = live.iter().position(|l| l.node_id == me).expect("watcher");
    all[at].refresh().expect("refresh");
    // A peer that is neither the node nor one of its watchers, told nothing.
    let other = (1..30)
        .find(|i| !ring.contains(&format!("n{i}")))
        .map(|i| &all[i])
        .expect("a peer");
    other.refresh().expect("refresh");
    assert!(
        other
            .current()
            .iter()
            .any(|l| l.node_id == "n0" && !l.revoked)
    );
    let counts = Arc::new(HeartbeatCounts::default());
    assert_eq!(
        judge(&all[at], at, &counts).act(&dead(&["n0"]), &me, &["n0".to_owned()], false, false),
        vec!["n0"]
    );
    assert!(
        !other
            .enrolled_ids()
            .expect("index")
            .contains(&"n0".to_owned()),
        "the verdict took it off the members index"
    );
    other.refresh().expect("refresh");
    assert!(
        other
            .current()
            .iter()
            .find(|l| l.node_id == "n0")
            .is_none_or(|l| l.revoked),
        "gone from the view at its next refresh"
    );
}
