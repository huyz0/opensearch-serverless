//! From a silent node to a verdict (spec `docs/specs/lease-heartbeat`): ask
//! the node's other watchers and three peers outside its ring to ping it,
//! check this node is not itself the one cut off, and only then revoke.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use oss_cluster::lease::heartbeat::{answers_heartbeats, probe_peers, watchers, zoned_probe_peers};
use oss_cluster::lease::verdict::{PROBES, Probe, Spent, cap_per_minute, is_dead};
use oss_cluster::lease::{DeadOutcome, Membership};
use oss_format::NodeLease;

use super::ping::Ping;
use super::zone_down::{Standing, standing};

/// What a node found when it asked the others about `suspect`: whether it is
/// dead by the verdict rule. Probes run at once, so a verdict waits one
/// timeout, not one a peer. With `zones`, the probes are taken outside the
/// suspect's zone first, from a third zone before this node's.
pub fn is_dead_by_evidence(
    ping: &dyn Ping,
    live: &[NodeLease],
    me: &str,
    suspect: &NodeLease,
    zones: bool,
) -> bool {
    let ring = watchers(suspect, live);
    let mut exclude = ring.clone(); // ALLOC: the ring and this node, a few ids.
    exclude.push(me.to_owned()); // ALLOC: one id.
    let find = |id: &String| live.iter().find(|l| &l.node_id == id);
    // ALLOC: the other watchers and the probes, at most WATCHERS + PROBES leases.
    let other_watchers: Vec<&NodeLease> =
        ring.iter().filter(|w| *w != me).filter_map(find).collect();
    // ALLOC: at most PROBES leases.
    let my_zone = live
        .iter()
        .find(|l| l.node_id == me)
        .and_then(NodeLease::zone);
    let chosen = if zones {
        zoned_probe_peers(suspect, my_zone, live, &exclude, PROBES)
    } else {
        probe_peers(&suspect.node_id, live, &exclude, PROBES)
    };
    // ALLOC: at most PROBES leases.
    let peers: Vec<&NodeLease> = chosen.iter().filter_map(find).collect();
    let asked = |vias: &[&NodeLease]| -> Vec<Probe> {
        std::thread::scope(|scope| {
            // ALLOC: one thread and one answer a peer asked, at most WATCHERS + PROBES.
            let handles: Vec<_> = vias
                .iter()
                .map(|via| scope.spawn(|| ping.probe(via, suspect)))
                .collect(); // ALLOC: one handle a peer asked.
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or(Probe::Unreachable))
                .collect() // ALLOC: one answer a peer asked.
        })
    };
    let silent_watchers = 1_usize.saturating_add(
        asked(&other_watchers)
            .iter()
            .filter(|p| **p == Probe::Silent)
            .count(),
    );
    is_dead(silent_watchers, &asked(&peers))
}

/// Whether this node is probably the one cut off: too many of a sample of
/// peers outside the suspect's ring do not answer it.
pub fn is_cut_off(ping: &dyn Ping, live: &[NodeLease], me: &str, suspect: &NodeLease) -> bool {
    standing(ping, live, me, suspect, false) == Standing::CutOff
}

/// Whether the suspect answers a ping as the process the lease names. The
/// evidence is seconds old by the time a verdict is taken, so a node that
/// woke in between is asked once more before its lease is revoked.
fn answers_now(ping: &dyn Ping, suspect: &NodeLease) -> bool {
    ping.ping(suspect).is_some_and(|ack| ack.same_process)
}

/// Turns suspects into revokes: at most [`cap_per_minute`] a minute from
/// this node and from the whole cluster, and none while it is cut off.
pub struct Judge {
    membership: Arc<Membership>,
    spent: Mutex<Spent>,
    origin: Instant,
}

impl Judge {
    /// A judge revoking through `membership`.
    pub fn new(membership: Arc<Membership>) -> Self {
        Self {
            membership,
            spent: Mutex::new(Spent::default()),
            origin: Instant::now(),
        }
    }

    /// Takes a verdict for each of `suspects` that the evidence says is dead
    /// and records it; gives the ids it recorded. The suspect's lease is the
    /// witness: a verdict is recorded only once the lease read shows it
    /// missed a renewal (`Membership::revoke_missed`), and the verdict slot
    /// is taken only then, so a node cut off from its peers that still
    /// renews is never revoked. While `anchored` (the 300 s anchor stamp,
    /// whose renewals are 100 s apart) the peers' agreement alone records
    /// it (`Membership::revoke_dead`), which is the anchor's point. With
    /// `zones`, a suspect whose zone alone explains the peers this node
    /// cannot hear is judged too, against one `zone#<zone>` slot for all of
    /// that zone.
    pub fn act(
        &self,
        ping: &dyn Ping,
        me: &str,
        suspects: &[String],
        zones: bool,
        anchored: bool,
    ) -> Vec<String> {
        let mut recorded = Vec::new(); // ALLOC: the verdicts of one round, at most the cap.
        if suspects.is_empty() {
            return recorded;
        }
        let live: Vec<NodeLease> = self
            .membership
            .current()
            .iter()
            .filter(|l| !l.revoked && answers_heartbeats(l))
            .cloned() // ALLOC: one lease a live node, at most max_members.
            .collect(); // ALLOC: one lease a live node, at most max_members.
        let cap = cap_per_minute(live.len());
        for id in suspects {
            let Some(suspect) = live.iter().find(|l| &l.node_id == id) else {
                continue;
            };
            if !is_dead_by_evidence(ping, &live, me, suspect, zones) {
                continue;
            }
            let judged = standing(ping, &live, me, suspect, zones);
            if judged == Standing::CutOff || answers_now(ping, suspect) {
                continue;
            }
            let now = u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX);
            let zone = match judged {
                Standing::ZoneDown(zone) => Some(zone),
                _ => None,
            };
            // ALLOC: the slot's name, one a verdict.
            let who = zone.as_ref().map_or_else(
                || format!("{id}#{}", suspect.ephemeral_id),
                |zone| format!("zone#{zone}"),
            );
            // This node's own count first, with no request; then the
            // cluster's register, so the cap holds across observers. A zone's
            // suspects share its one slot.
            let mut admit = || {
                let mut spent = self.spent.lock().unwrap_or_else(PoisonError::into_inner);
                let local = if zone.is_some() {
                    spent.take_as(now, cap, &who)
                } else {
                    spent.take(now, cap)
                };
                drop(spent);
                local
                    && self
                        .membership
                        .take_verdict_slot(&who, cap)
                        .unwrap_or(false)
            };
            let outcome = if anchored && zone.is_none() {
                if !admit() {
                    break;
                }
                self.membership
                    .revoke_dead(&suspect.node_id, &suspect.ephemeral_id)
            } else {
                // Asked only once the lease read shows a missed renewal, so
                // a cut that the suspect's renewals cross spends no slot.
                let outcome = self.membership.revoke_missed(
                    &suspect.node_id,
                    &suspect.ephemeral_id,
                    &mut admit,
                );
                if outcome == DeadOutcome::Withheld {
                    break;
                }
                outcome
            };
            if matches!(outcome, DeadOutcome::Revoked | DeadOutcome::Finished) {
                recorded.push(id.clone()); // ALLOC: one id a verdict.
                // A node that is alive after all renews at once on this.
                ping.notify_dead(suspect);
            }
        }
        recorded
    }
}

#[cfg(test)]
mod tests {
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
        assert!(!is_cut_off(&dead(&[]), &live, &me, suspect));
        let blind = Fake {
            blind: true,
            ..Fake::default()
        };
        assert!(is_cut_off(&blind, &live, &me, suspect));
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
        let judge = Judge::new(Arc::clone(&m));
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
    }

    #[test]
    fn a_silent_node_with_a_fresh_lease_is_not_revoked_and_spends_no_slot() {
        let (m, clock) = fleet(30);
        let judge = Judge::new(Arc::clone(&m));
        let ids: Vec<String> = ["n3", "n4", "n5"].map(str::to_owned).to_vec();
        let down = dead(&["n3", "n4", "n5"]);
        assert!(
            judge.act(&down, "n0", &ids, false, false).is_empty(),
            "peers agree, but every lease is still renewed"
        );
        assert!(ids.iter().all(|id| !revoked(&m, id)));
        assert!(down.told.lock().unwrap().is_empty());
        clock.pause(LAPSED);
        assert_eq!(
            judge.act(&down, "n0", &ids, false, false).len(),
            cap_per_minute(30),
            "the refused verdicts took none of the minute's slots"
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
}
