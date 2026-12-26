//! A lost zone judged, and what is still left alone (spec
//! `docs/specs/zone-loss-takeover`, AC-2 and AC-3).
// ARITH: fleet sizes and clock steps are small; an overflow panics the
// test, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_cluster::lease::heartbeat::{HEARTBEAT_ROLE, watchers};
use oss_cluster::lease::verdict::{Probe, cap_per_minute};
use oss_cluster::lease::{LeaseClock, LeaseConfig, Membership};
use oss_format::NodeLease;
use oss_transport::actions::lease::HeartbeatAck;

use super::super::decide::Judge;
use super::super::ping::Ping;
use super::*;

const TTL: i64 = 60_000;
const ZONES: [&str; 3] = ["a", "b", "c"];

/// A clock the test moves.
#[derive(Default)]
struct Clock(AtomicI64);

impl LeaseClock for Clock {
    fn now_millis(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn pause(&self, pause: Duration) {
        let millis = i64::try_from(pause.as_millis()).unwrap_or(i64::MAX);
        self.0.fetch_add(millis, Ordering::SeqCst);
    }
}

fn lease(i: usize, zone: &str) -> NodeLease {
    let mut l = NodeLease::new(&format!("n{i}"), "e", &format!("127.0.0.1:{}", 9300 + i), 0);
    l.set_roles(vec![HEARTBEAT_ROLE.to_owned()]);
    l.set_zone(Some(zone.to_owned()));
    l
}

/// `n` nodes spread over `zones`, node i in zone i mod the count.
fn fleet(n: usize, zones: &[&str]) -> Vec<NodeLease> {
    (0..n).map(|i| lease(i, zones[i % zones.len()])).collect()
}

fn in_zone(live: &[NodeLease], zone: &str) -> HashSet<String> {
    live.iter()
        .filter(|l| l.zone() == Some(zone))
        .map(|l| l.node_id.clone())
        .collect()
}

fn ack() -> HeartbeatAck {
    HeartbeatAck {
        same_process: true,
        held: 0,
        cap: 0,
        in_use: 0,
        refused: 0,
        draining: false,
    }
}

/// What one observer hears: `deaf` are the nodes it cannot reach, `dead`
/// the nodes nobody can reach, and `cut` two zones that cannot reach each
/// other.
#[derive(Default)]
struct Heard {
    deaf: HashSet<String>,
    dead: HashSet<String>,
    cut: Option<(&'static str, &'static str)>,
}

impl Ping for Heard {
    fn ping(&self, lease: &NodeLease) -> Option<HeartbeatAck> {
        (!self.deaf.contains(&lease.node_id) && !self.dead.contains(&lease.node_id)).then(ack)
    }

    fn probe(&self, via: &NodeLease, target: &NodeLease) -> Probe {
        if self.deaf.contains(&via.node_id) || self.dead.contains(&via.node_id) {
            Probe::Unreachable
        } else if self.dead.contains(&target.node_id) {
            Probe::Silent
        } else if let Some((x, y)) = self.cut
            && [(via.zone(), target.zone()), (target.zone(), via.zone())]
                .contains(&(Some(x), Some(y)))
        {
            Probe::Silent
        } else {
            Probe::Answered
        }
    }
}

/// The fleet's memberships over one store and clock; the first is the
/// observer's view, refreshed.
struct World {
    store: Arc<dyn BlobStore>,
    clock: Arc<Clock>,
    observer: Arc<Membership>,
    live: Vec<NodeLease>,
}

impl World {
    fn new(live: Vec<NodeLease>) -> Self {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let clock = Arc::new(Clock(AtomicI64::new(1_700_000_000_000)));
        let mut first = None;
        for l in &live {
            let m = Arc::new(
                Membership::new(
                    Arc::clone(&store),
                    "d/",
                    Arc::clone(&clock) as Arc<dyn LeaseClock>,
                    LeaseConfig {
                        ttl_millis: TTL,
                        max_members: 64,
                        conditional_deletes: false,
                    },
                )
                .expect("membership"),
            );
            m.renew(l).expect("renew");
            first = first.or(Some(m));
        }
        let observer = first.expect("one node");
        observer.refresh().expect("refresh");
        Self {
            store,
            clock,
            observer,
            live,
        }
    }

    /// Moves the clock past every lease's second missed renewal: two
    /// thirds of the lease time and the skew margin.
    fn past_renewal(&self) {
        let skew = self.observer.skew_margin_millis();
        self.clock
            .0
            .fetch_add(TTL * 2 / 3 + skew + 1, Ordering::SeqCst);
    }

    /// Moves the clock a renewal period and a late tick on: a node that
    /// renews late, but renews.
    fn one_late_period(&self) {
        let skew = self.observer.skew_margin_millis();
        self.clock
            .0
            .fetch_add(TTL / 3 + skew + 2_000, Ordering::SeqCst);
    }

    /// Whether `id`'s lease is revoked or gone, as a node starting now
    /// reads the store (an observer keeps a held copy for a while).
    fn revoked(&self, id: &str) -> bool {
        let fresh = Membership::new(
            Arc::clone(&self.store),
            "d/",
            Arc::clone(&self.clock) as Arc<dyn LeaseClock>,
            LeaseConfig {
                ttl_millis: TTL,
                max_members: 64,
                conditional_deletes: false,
            },
        )
        .expect("membership");
        fresh.refresh().expect("refresh");
        fresh
            .current()
            .iter()
            .find(|l| l.node_id == id)
            .is_none_or(|l| l.revoked)
    }

    /// A watcher of `suspect` in `zone`, the observer that judges it.
    fn watcher_in(&self, suspect: &str, zone: &str) -> String {
        let s = self.live.iter().find(|l| l.node_id == suspect).unwrap();
        watchers(s, &self.live)
            .into_iter()
            .find(|w| {
                self.live
                    .iter()
                    .any(|l| &l.node_id == w && l.zone() == Some(zone))
            })
            .expect("a watcher in that zone")
    }
}

fn sample_of<'a>(live: &'a [NodeLease], ids: &[&str]) -> Vec<&'a NodeLease> {
    ids.iter()
        .map(|id| live.iter().find(|l| l.node_id == *id).unwrap())
        .collect()
}

// docs/specs/zone-loss-takeover AC-2, AC-3
#[test]
fn only_the_suspects_zone_alone_with_three_zones_and_an_answer_outside_is_a_lost_zone() {
    let live = fleet(6, &ZONES); // n0 a, n1 b, n2 c, n3 a, n4 b, n5 c
    let sample = sample_of(&live, &["n0", "n3", "n2", "n5"]);
    let a_down = [true, true, false, false];
    assert_eq!(
        lost_zone(&live, Some("b"), Some("a"), &sample, &a_down),
        Some("a")
    );
    // A failure outside the suspect's zone: two zones silent to this node.
    let c_too = [true, true, true, false];
    assert_eq!(
        lost_zone(&live, Some("b"), Some("a"), &sample, &c_too),
        None
    );
    // Nothing outside answered.
    let all = [true, true, true, true];
    assert_eq!(lost_zone(&live, Some("b"), Some("a"), &sample, &all), None);
    // The observer's own zone, or no zone, is never judged lost.
    assert_eq!(
        lost_zone(&live, Some("a"), Some("a"), &sample, &a_down),
        None
    );
    assert_eq!(lost_zone(&live, None, Some("a"), &sample, &a_down), None);
    assert_eq!(lost_zone(&live, Some("b"), None, &sample, &a_down), None);
    // One silent node in the zone, or one of two: not a lost zone.
    let one = [true, false, false, false];
    assert_eq!(lost_zone(&live, Some("b"), Some("a"), &sample, &one), None);
    let lone = sample_of(&live, &["n0", "n2", "n5"]);
    assert_eq!(
        lost_zone(&live, Some("b"), Some("a"), &lone, &[true, false, false]),
        None
    );
    // Two zones in the fleet: no relaxation.
    let two = fleet(6, &["a", "b"]);
    let sample = sample_of(&two, &["n0", "n2", "n1", "n3"]);
    assert_eq!(
        lost_zone(&two, Some("b"), Some("a"), &sample, &a_down),
        None
    );
}

// docs/specs/zone-loss-takeover AC-2: a whole zone silent is revoked in one
// round, past the per-node cap, once its leases missed a renewal.
#[test]
fn a_lost_zone_is_revoked_in_one_round_once_its_leases_missed_a_renewal() {
    let world = World::new(fleet(30, &ZONES));
    let down = in_zone(&world.live, "a");
    let heard = Heard {
        dead: down.clone(),
        ..Heard::default()
    };
    let judge = Judge::new(Arc::clone(&world.observer));
    let mut suspects: Vec<String> = down.iter().cloned().collect();
    suspects.sort();
    let me = world.watcher_in(&suspects[0], "b");
    // On, before a renewal was missed: the leases are the witness.
    assert!(judge.act(&heard, &me, &suspects, true, false).is_empty());
    // A zone cut off from every peer but still renewing in S3, a period
    // late: still nothing, though every probe is silent.
    world.one_late_period();
    assert!(judge.act(&heard, &me, &suspects, true, false).is_empty());
    assert!(suspects.iter().all(|s| !world.revoked(s)));
    // That spent no slot: a plain verdict can still take the whole cap.
    let cap = cap_per_minute(world.live.len());
    for i in 0..cap {
        assert!(
            world
                .observer
                .take_verdict_slot(&format!("x{i}"), cap)
                .unwrap()
        );
    }
    // Off: verdicts a node at a time, never more than the cap a minute.
    let world = World::new(fleet(30, &ZONES));
    world.past_renewal();
    let judge = Judge::new(Arc::clone(&world.observer));
    assert!(judge.act(&heard, &me, &suspects, false, false).len() <= cap);
    let world = World::new(fleet(30, &ZONES));
    let judge = Judge::new(Arc::clone(&world.observer));
    world.past_renewal();
    let recorded = judge.act(&heard, &me, &suspects, true, false);
    assert_eq!(recorded.len(), suspects.len(), "{recorded:?}");
    assert!(recorded.len() > cap, "one zone slot, not one a node");
    assert!(suspects.iter().all(|s| world.revoked(s)));
    assert!(!world.revoked(&me));
}

// docs/specs/zone-loss-takeover AC-2: a cut between two zones that a third
// zone reaches revokes nothing, even past a renewal.
#[test]
fn a_one_sided_cut_between_two_zones_revokes_nothing() {
    let world = World::new(fleet(30, &ZONES));
    let a = in_zone(&world.live, "a");
    let heard = Heard {
        deaf: a.clone(),
        cut: Some(("a", "b")),
        ..Heard::default()
    };
    let judge = Judge::new(Arc::clone(&world.observer));
    let mut suspects: Vec<String> = a.into_iter().collect();
    suspects.sort();
    let me = world.watcher_in(&suspects[0], "b");
    world.past_renewal();
    assert!(judge.act(&heard, &me, &suspects, true, false).is_empty());
    assert!(suspects.iter().all(|s| !world.revoked(s)));
}

// docs/specs/zone-loss-takeover AC-3: an observer that two zones cannot
// hear still stands down.
#[test]
fn a_minority_observer_still_stands_down() {
    let live = fleet(30, &ZONES);
    let mut deaf = in_zone(&live, "a");
    deaf.extend(in_zone(&live, "b"));
    let heard = Heard {
        deaf,
        ..Heard::default()
    };
    let me = live.iter().find(|l| l.zone() == Some("c")).unwrap();
    for suspect in live.iter().filter(|l| l.zone() == Some("a")) {
        assert_eq!(
            standing(&heard, &live, &me.node_id, suspect, true, 0),
            Standing::CutOff,
            "{}",
            suspect.node_id
        );
    }
}

// docs/specs/zone-loss-takeover AC-2: the slot a lost zone takes is the
// cluster's, so a second observer takes no other.
#[test]
fn a_second_observer_of_the_same_lost_zone_shares_its_slot() {
    let world = World::new(fleet(30, &ZONES));
    let down = in_zone(&world.live, "a");
    let heard = Heard {
        dead: down.clone(),
        ..Heard::default()
    };
    let mut suspects: Vec<String> = down.into_iter().collect();
    suspects.sort();
    world.past_renewal();
    let cap = cap_per_minute(world.live.len());
    // Another zone's verdicts spent all but one slot.
    for i in 0..cap - 1 {
        assert!(
            world
                .observer
                .take_verdict_slot(&format!("x{i}"), cap)
                .unwrap()
        );
    }
    let (half, rest) = suspects.split_at(suspects.len() / 2);
    let first = Judge::new(Arc::clone(&world.observer));
    let me = world.watcher_in(&half[0], "b");
    assert_eq!(first.act(&heard, &me, half, true, false).len(), half.len());
    let second = Judge::new(Arc::clone(&world.observer));
    let other = world.watcher_in(&rest[0], "c");
    assert_eq!(
        second.act(&heard, &other, rest, true, false).len(),
        rest.len()
    );
    assert!(
        !world.observer.take_verdict_slot("y", cap).unwrap(),
        "the cap is spent"
    );
}

// docs/specs/zone-loss-takeover AC-2: with the cap spent by other verdicts,
// the zone slot is refused and the round ends with nothing revoked.
#[test]
fn a_refused_zone_slot_revokes_nothing() {
    let world = World::new(fleet(30, &ZONES));
    let down = in_zone(&world.live, "a");
    let heard = Heard {
        dead: down.clone(),
        ..Heard::default()
    };
    let mut suspects: Vec<String> = down.into_iter().collect();
    suspects.sort();
    world.past_renewal();
    let cap = cap_per_minute(world.live.len());
    for i in 0..cap {
        assert!(
            world
                .observer
                .take_verdict_slot(&format!("x{i}"), cap)
                .unwrap()
        );
    }
    let judge = Judge::new(Arc::clone(&world.observer));
    let me = world.watcher_in(&suspects[0], "b");
    assert!(judge.act(&heard, &me, &suspects, true, false).is_empty());
    assert!(suspects.iter().all(|s| !world.revoked(s)));
}

// docs/specs/zone-loss-takeover Z1: a suspect whose zone-mate is one of its
// watchers has one silent zone-mate in the sample; the watcher, pinged as
// evidence of its zone, makes the second, so the zone is judged lost
// whichever of its suspects is judged first.
#[test]
fn a_zone_mate_among_the_suspects_watchers_counts_toward_a_lost_zone() {
    let live = fleet(9, &ZONES); // three nodes a zone
    let (suspect, mate) = live
        .iter()
        .find_map(|s| {
            let ring = watchers(s, &live);
            ring.iter()
                .find(|w| {
                    live.iter()
                        .any(|l| &l.node_id == *w && l.zone() == s.zone())
                })
                .map(|w| (s.clone(), w.clone()))
        })
        .expect("a suspect watched by a zone-mate");
    let zone = suspect.zone().expect("a zone").to_owned();
    let observer = watchers(&suspect, &live)
        .into_iter()
        .find(|w| w != &mate)
        .expect("a watcher in another zone");
    let heard = Heard {
        dead: in_zone(&live, &zone),
        ..Heard::default()
    };
    assert_eq!(
        standing(&heard, &live, &observer, &suspect, true, 0),
        Standing::ZoneDown(zone)
    );
    // With the zone verdict off the mate is not asked: one silent node in
    // a sample of five is clear.
    assert_eq!(
        standing(&heard, &live, &observer, &suspect, false, 0),
        Standing::Clear
    );
}
