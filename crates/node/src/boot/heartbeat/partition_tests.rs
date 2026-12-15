//! Partition and propagation tests of the verdict judge (spec
//! `docs/specs/lease-heartbeat` AC-4 and AC-5): many observers, each with its
//! own membership over one store, split into sides that hear only their own.

use super::*;
use oss_cluster::lease::heartbeat::watchers;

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
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(4 << 20, 1));
    let all = (0..n)
        .map(|i| {
            let m = Membership::new(
                Arc::clone(&store),
                "d/",
                Arc::clone(&clock) as Arc<dyn LeaseClock>,
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 128,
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

/// The fleet split at `cut`: nodes below it on one side, the rest on the
/// other. After [`LAPSED`], the side below the cut renews only when
/// `small_renews` (the store is reachable from both sides) and the other
/// side always does.
fn split(n: usize, cut: usize, small_renews: bool) -> Vec<Arc<Membership>> {
    let (all, clock) = observers(n);
    clock.pause(LAPSED);
    for (i, m) in all.iter().enumerate() {
        if i >= cut || small_renews {
            m.renew(&lease(i)).expect("renew");
        }
    }
    all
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
        let judge = Judge::new(Arc::clone(m)).with_counts(Arc::clone(&counts));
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
        let all = split(100, cut, true);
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
    // 60/40 and 90/10 of a hundred nodes, the small side cut off from the
    // store too: its leases lapse.
    for cut in [40, 10] {
        let all = split(100, cut, false);
        let (small, large) = (ids(0..cut), ids(cut..100));
        let (from_small, counts_small) = judge_from(&all, 0..cut, &small);
        assert!(from_small.is_empty(), "cut {cut}: the small side");
        assert_eq!(
            counts_small.count(Step::StoodDown),
            counts_small.count(Step::DeadByEvidence),
            "cut {cut}: every small-side observer the evidence convinced stood down"
        );
        assert_eq!(revoked_in(&all[0], cut..100), 0, "cut {cut}");
        let (from_large, counts_large) = judge_from(&all, cut..100, &large);
        assert!(
            from_large.len() <= cap_per_minute(100),
            "cut {cut}: {from_large:?} past the cluster's cap"
        );
        assert!(from_large.iter().all(|id| small.contains(id)), "cut {cut}");
        assert_eq!(revoked_in(&all[cut], 0..100), from_large.len(), "cut {cut}");
        if cut == 10 {
            assert!(
                !from_large.is_empty(),
                "a tenth lost still reaches verdicts through the sample: {:?}",
                counts_large.count(Step::StoodDown)
            );
        }
    }
}

#[test]
fn a_paused_observer_resumes_without_a_verdict() {
    let (all, clock) = observers(30);
    let paused = &all[0];
    paused.refresh().expect("refresh");
    // Away for longer than two renewals; every other node renewed meanwhile.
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
    let counts = Arc::new(HeartbeatCounts::default());
    let judge = Judge::new(Arc::clone(paused)).with_counts(Arc::clone(&counts));
    let everyone = Side(ids(0..30));
    assert!(
        judge
            .act(&everyone, "n0", &suspects, false, false)
            .is_empty()
    );
    assert_eq!(counts.count(Step::DeadByEvidence), 0, "the others answer");
    assert_eq!(revoked_in(paused, 0..30), 0);
}

#[test]
fn a_peer_the_dead_notice_never_reached_learns_the_verdict_at_its_next_refresh() {
    let all = split(30, 1, false);
    let live = live(30);
    let me = asker(&live, &live[0]);
    let at = live.iter().position(|l| l.node_id == me).expect("watcher");
    let judge = Judge::new(Arc::clone(&all[at]));
    all[at].refresh().expect("refresh");
    let other = &all[(at + 1) % 30];
    other.refresh().expect("refresh");
    let holds_live = |m: &Membership| m.current().iter().any(|l| l.node_id == "n0" && !l.revoked);
    assert!(holds_live(other));
    let fleet = dead(&["n0"]);
    assert_eq!(
        judge.act(&fleet, &me, &["n0".to_owned()], false, false),
        vec!["n0"]
    );
    // Another peer, told nothing, holds n0 live until it refreshes once.
    assert!(holds_live(other), "no message reached it");
    other.refresh().expect("refresh");
    assert!(
        other
            .current()
            .iter()
            .find(|l| l.node_id == "n0")
            .is_none_or(|l| l.revoked),
        "gone from the view after one refresh"
    );
}
