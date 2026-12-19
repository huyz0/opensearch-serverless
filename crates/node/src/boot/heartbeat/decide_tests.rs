//! Tests of the verdict judge.

use super::*;
use oss_blob::{BlobStore, Emulator};
use oss_cluster::lease::heartbeat::HEARTBEAT_ROLE;
use oss_cluster::lease::{LeaseClock, LeaseConfig};
use oss_transport::actions::lease::HeartbeatAck;
use std::collections::HashSet;
use std::sync::atomic::{AtomicI64, Ordering};

/// A fleet where `dead` nodes answer nobody, and `blind` is an observer
/// that hears nobody.
#[derive(Default)]
struct Fake {
    dead: HashSet<String>,
    blind: bool,
    told: Mutex<Vec<String>>,
    /// The peers told that a process was dead.
    peers_told: Mutex<Vec<String>>,
    /// The processes whose waiting calls were ended.
    ended: Mutex<Vec<String>>,
}

impl Ping for Fake {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        (!self.blind && !self.dead.contains(&lease.node_id)).then_some(HeartbeatAck {
            same_process: true,
            held: 0,
            cap: 0,
            in_use: 0,
            refused: 0,
            draining: false,
        })
    }

    fn notify_dead(&self, lease: &NodeLease) {
        self.told.lock().unwrap().push(lease.node_id.clone());
    }

    fn end_calls_to(&self, lease: &NodeLease) {
        self.ended.lock().unwrap().push(lease.node_id.clone());
    }

    fn tell_dead_to(&self, peer: &NodeLease, dead: &NodeLease) {
        self.peers_told
            .lock()
            .unwrap()
            .push(format!("{}:{}", peer.node_id, dead.node_id));
    }

    fn probe(&self, via: &NodeLease, target: &NodeLease) -> Probe {
        if self.dead.contains(&via.node_id) {
            Probe::Unreachable
        } else if self.dead.contains(&target.node_id) {
            Probe::Silent
        } else {
            Probe::Answered
        }
    }
}

fn dead(ids: &[&str]) -> Fake {
    Fake {
        dead: ids.iter().map(|i| (*i).to_owned()).collect(),
        blind: false,
        told: Mutex::default(),
        peers_told: Mutex::default(),
        ended: Mutex::default(),
    }
}

fn lease(i: usize) -> NodeLease {
    let mut l = NodeLease::new(
        &format!("n{i}"),
        "e",
        &format!("127.0.0.1:{}", 9300_usize.saturating_add(i)),
        0,
    );
    l.set_roles(vec![HEARTBEAT_ROLE.to_owned()]);
    l.set_zone(Some(if i.is_multiple_of(2) { "a" } else { "b" }.to_owned()));
    l
}

fn live(n: usize) -> Vec<NodeLease> {
    (0..n).map(lease).collect()
}

/// The first of the suspect's watchers, which is the one asking.
fn asker(live: &[NodeLease], suspect: &NodeLease) -> String {
    watchers(suspect, live).remove(0)
}

#[test]
fn a_node_every_peer_finds_silent_is_dead_and_one_answer_saves_it() {
    let live = live(12);
    let suspect = &live[3];
    let me = asker(&live, suspect);
    assert!(is_dead_by_evidence(
        &dead(&["n3"]),
        &live,
        &me,
        suspect,
        false
    ));
    // Only this node cannot reach it: the others' probes answer.
    assert!(!is_dead_by_evidence(&dead(&[]), &live, &me, suspect, false));
}

#[test]
fn a_dead_watcher_is_no_vote_so_two_live_silent_watchers_are_still_needed() {
    let live = live(12);
    let suspect = &live[3];
    let me = asker(&live, suspect);
    let ring = watchers(suspect, &live);
    let mut gone = vec!["n3"];
    gone.extend(ring.iter().filter(|w| **w != me).map(String::as_str));
    assert!(
        !is_dead_by_evidence(&dead(&gone), &live, &me, suspect, false),
        "the other watchers are down too: one vote"
    );
}

#[test]
fn an_observer_that_hears_few_of_its_peers_stands_down() {
    let live = live(30);
    let suspect = &live[3];
    let me = asker(&live, suspect);
    assert!(!is_cut_off(&dead(&[]), &live, &me, suspect, 0));
    let blind = Fake {
        blind: true,
        ..Fake::default()
    };
    assert!(is_cut_off(&blind, &live, &me, suspect, 0));
}

/// A clock the test moves.
struct Clock(AtomicI64);

impl LeaseClock for Clock {
    fn now_millis(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn pause(&self, pause: std::time::Duration) {
        let millis = i64::try_from(pause.as_millis()).unwrap_or(i64::MAX);
        self.0.fetch_add(millis, Ordering::SeqCst);
    }
}

/// Past two missed renewals of a 60 s lease and its skew margin, still
/// before it expires.
const LAPSED: std::time::Duration = std::time::Duration::from_secs(45);

/// `n` nodes' memberships renewed at the clock's start, the first one's
/// returned with the clock they share.
fn fleet(n: usize) -> (Arc<Membership>, Arc<Clock>) {
    let clock = Arc::new(Clock(AtomicI64::new(1_700_000_000_000)));
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
    let mut first = None;
    for i in 0..n {
        let m = Arc::new(
            Membership::new(
                Arc::clone(&store),
                "d/",
                Arc::clone(&clock) as Arc<dyn LeaseClock>,
                LeaseConfig {
                    ttl_millis: 60_000,
                    max_members: 64,
                    conditional_deletes: false,
                },
            )
            .expect("membership"),
        );
        m.renew(&lease(i)).expect("renew");
        first = first.or(Some(m));
    }
    let m = first.expect("one node");
    m.refresh().expect("refresh");
    (m, clock)
}

/// `n` nodes whose leases have all missed their renewals.
fn membership(n: usize) -> Arc<Membership> {
    let (m, clock) = fleet(n);
    clock.pause(LAPSED);
    m
}

fn revoked(m: &Membership, id: &str) -> bool {
    m.refresh().expect("refresh");
    m.current()
        .iter()
        .find(|l| l.node_id == id)
        .is_none_or(|l| l.revoked)
}

#[test]
fn a_dead_node_is_revoked_once_unless_the_observer_is_cut_off() {
    let m = membership(30);
    let counts = Arc::new(HeartbeatCounts::default());
    let judge = Judge::new(Arc::clone(&m)).with_counts(Arc::clone(&counts));
    let live = live(30);
    let me = asker(&live, &live[3]);
    let blind = Fake {
        blind: true,
        dead: ["n3".to_owned()].into(),
        ..Fake::default()
    };
    assert!(
        judge
            .act(&blind, &me, &["n3".to_owned()], false, false)
            .is_empty()
    );
    assert!(!revoked(&m, "n3"), "a cut-off observer revokes nobody");
    assert!(blind.told.lock().unwrap().is_empty(), "and tells nobody");
    assert_eq!(counts.count(Step::StoodDown), 1);
    assert_eq!(counts.count(Step::Verdict), 0);
    let fleet = dead(&["n3"]);
    assert_eq!(
        judge.act(&fleet, &me, &["n3".to_owned()], false, false),
        vec!["n3"]
    );
    assert!(revoked(&m, "n3"));
    assert_eq!(
        *fleet.told.lock().unwrap(),
        vec!["n3"],
        "the dead is told once"
    );
    let mut peers = fleet.peers_told.lock().unwrap().clone();
    peers.sort();
    let mut want: Vec<String> = (0..30)
        .map(|i| format!("n{i}"))
        .filter(|id| *id != "n3" && *id != me)
        .map(|id| format!("{id}:n3"))
        .collect();
    want.sort();
    assert_eq!(
        peers, want,
        "every live peer but the observer and the dead is told, once"
    );
    assert!(blind.peers_told.lock().unwrap().is_empty());
    assert_eq!(
        *fleet.ended.lock().unwrap(),
        vec!["n3"],
        "the calls waiting on the dead are ended, and only on a verdict"
    );
    assert!(blind.ended.lock().unwrap().is_empty());
    assert_eq!(counts.count(Step::Verdict), 1);
    assert_eq!(counts.count(Step::StoodDown), 1);
}

#[test]
fn a_silent_node_with_a_fresh_lease_is_not_revoked_and_spends_no_slot() {
    let (m, clock) = fleet(30);
    let counts = Arc::new(HeartbeatCounts::default());
    let judge = Judge::new(Arc::clone(&m)).with_counts(Arc::clone(&counts));
    let ids: Vec<String> = ["n3", "n4", "n5"].map(str::to_owned).to_vec();
    let down = dead(&["n3", "n4", "n5"]);
    assert!(
        judge.act(&down, "n0", &ids, false, false).is_empty(),
        "peers agree, but every lease is still renewed"
    );
    assert!(ids.iter().all(|id| !revoked(&m, id)));
    assert!(down.told.lock().unwrap().is_empty());
    assert_eq!(counts.count(Step::Suspect), 3);
    assert!(counts.count(Step::DeadByEvidence) > 0);
    assert_eq!(
        counts.count(Step::HeldFresh),
        counts.count(Step::DeadByEvidence),
        "every suspect the evidence calls dead is judged from its held lease"
    );
    assert_eq!(counts.count(Step::StoreCheck), 0);
    clock.pause(LAPSED);
    assert_eq!(
        judge.act(&down, "n0", &ids, false, false).len(),
        cap_per_minute(30),
        "the refused verdicts took none of the minute's slots"
    );
    assert_eq!(
        counts.count(Step::Verdict),
        u64::try_from(cap_per_minute(30)).expect("fits")
    );
    assert_eq!(
        counts.count(Step::StoreCheck),
        counts
            .count(Step::Verdict)
            .saturating_add(counts.count(Step::Withheld)),
        "each lapsed lease is read before its verdict or its wait for a slot"
    );
}

#[test]
fn an_anchored_verdict_needs_no_missed_renewal() {
    let (m, _clock) = fleet(30);
    let judge = Judge::new(Arc::clone(&m));
    let live = live(30);
    let me = asker(&live, &live[3]);
    assert_eq!(
        judge.act(&dead(&["n3"]), &me, &["n3".to_owned()], false, true),
        vec!["n3"]
    );
    assert!(revoked(&m, "n3"));
}

#[test]
fn a_node_takes_no_more_verdicts_a_minute_than_the_cap() {
    let m = membership(30);
    let judge = Judge::new(Arc::clone(&m));
    let ids: Vec<String> = ["n3", "n4", "n5"].map(str::to_owned).to_vec();
    let recorded = judge.act(&dead(&["n3", "n4", "n5"]), "n0", &ids, false, false);
    assert_eq!(recorded.len(), cap_per_minute(30), "two of three");
}

/// A node whose pings now work though every probe said silent.
struct Woke(Fake);
impl Ping for Woke {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        Fake::default().ping(lease)
    }
    fn probe(&self, via: &NodeLease, target: &NodeLease) -> Probe {
        self.0.probe(via, target)
    }
}

#[test]
fn a_node_that_answers_just_before_the_verdict_is_left_alone() {
    let m = membership(30);
    let judge = Judge::new(Arc::clone(&m));
    let live = live(30);
    let me = asker(&live, &live[3]);
    let woke = Woke(dead(&["n3"]));
    assert!(
        judge
            .act(&woke, &me, &["n3".to_owned()], false, false)
            .is_empty()
    );
    assert!(!revoked(&m, "n3"));
}

#[test]
fn the_cap_holds_across_observers_not_once_for_each() {
    let m = membership(30);
    let (first, second) = (Judge::new(Arc::clone(&m)), Judge::new(Arc::clone(&m)));
    let down = dead(&["n3", "n4", "n5"]);
    let all: Vec<String> = ["n3", "n4", "n5"].map(str::to_owned).to_vec();
    let recorded = first.act(&down, "n0", &all, false, false);
    assert_eq!(recorded.len(), cap_per_minute(30));
    let left: Vec<String> = all.into_iter().filter(|i| !recorded.contains(i)).collect();
    assert!(
        second.act(&down, "n0", &left, false, false).is_empty(),
        "the minute's slots are spent cluster-wide, though this observer spent none"
    );
    assert!(!revoked(&m, &left[0]));
}

#[test]
fn each_judgement_samples_under_a_new_salt() {
    let judge = Judge::new(membership(3));
    let first = judge.next_salt();
    assert_ne!(first, judge.next_salt());
    assert_ne!(
        Judge::new(membership(3)).next_salt(),
        first,
        "judges start apart"
    );
}

/// [`Fake`], noting whom it pinged.
struct Pinged(Fake, Mutex<HashSet<String>>);

impl Ping for Pinged {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        self.1.lock().unwrap().insert(lease.node_id.clone());
        self.0.ping(lease)
    }
    fn probe(&self, via: &NodeLease, target: &NodeLease) -> Probe {
        self.0.probe(via, target)
    }
}

#[test]
fn two_judgements_of_one_suspect_ask_different_samples() {
    // Fresh leases: each judgement runs to the witness and revokes nothing.
    let (m, _clock) = fleet(30);
    let judge = Judge::new(Arc::clone(&m));
    let live = live(30);
    let me = asker(&live, &live[3]);
    let asked = |judge: &Judge| {
        let pinged = Pinged(dead(&["n3"]), Mutex::default());
        assert!(
            judge
                .act(&pinged, &me, &["n3".to_owned()], false, false)
                .is_empty()
        );
        pinged.1.into_inner().unwrap()
    };
    let first = asked(&judge);
    assert!(first.len() > 20, "the sample and the suspect: {first:?}");
    assert_ne!(first, asked(&judge));
}

#[path = "partition_tests.rs"]
mod partition;

#[test]
fn back_from_an_outage_a_node_writes_no_verdict_and_spends_no_slot() {
    let (m, clock) = fleet(30);
    m.set_outage_grace(true);
    // Everyone lapses; this node renews first.
    clock.pause(std::time::Duration::from_secs(61));
    m.renew(&lease(0)).expect("renew");
    assert!(m.in_outage_grace_now());
    let judge = Judge::new(Arc::clone(&m));
    let live = live(30);
    let me = asker(&live, &live[3]);
    let n3 = ["n3".to_owned()];
    for _ in 0..cap_per_minute(30) {
        assert!(judge.act(&dead(&["n3"]), &me, &n3, false, true).is_empty());
    }
    assert!(m.read("n3").unwrap().is_some_and(|l| !l.revoked));
    // A lifetime on, renewing in time, the silent node is judged: its slot
    // is still there.
    for _ in 0..3 {
        clock.pause(std::time::Duration::from_secs(20));
        m.renew(&lease(0)).expect("renew");
    }
    clock.pause(std::time::Duration::from_secs(1));
    assert!(!m.in_outage_grace_now());
    assert_eq!(judge.act(&dead(&["n3"]), &me, &n3, false, true), vec!["n3"]);
}
