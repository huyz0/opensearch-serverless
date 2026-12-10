//! From a silent node to a verdict (spec `docs/specs/lease-heartbeat`): ask
//! the node's other watchers and three peers outside its ring to ping it,
//! check this node is not itself the one cut off, and only then revoke.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use oss_cluster::lease::heartbeat::{answers_heartbeats, probe_peers, watchers};
use oss_cluster::lease::verdict::{
    PROBES, Probe, SAMPLE, Spent, cap_per_minute, is_dead, stands_down,
};
use oss_cluster::lease::{DeadOutcome, Membership};
use oss_format::NodeLease;

use super::ping::Ping;

/// What a node found when it asked the others about `suspect`: whether it is
/// dead by the verdict rule. Probes run at once, so a verdict waits one
/// timeout, not one a peer.
pub fn is_dead_by_evidence(
    ping: &dyn Ping,
    live: &[NodeLease],
    me: &str,
    suspect: &NodeLease,
) -> bool {
    let ring = watchers(suspect, live);
    let mut exclude = ring.clone(); // ALLOC: the ring and this node, a few ids.
    exclude.push(me.to_owned()); // ALLOC: one id.
    let find = |id: &String| live.iter().find(|l| &l.node_id == id);
    // ALLOC: the other watchers and the probes, at most WATCHERS + PROBES leases.
    let other_watchers: Vec<&NodeLease> =
        ring.iter().filter(|w| *w != me).filter_map(find).collect();
    // ALLOC: at most PROBES leases.
    let peers: Vec<&NodeLease> = probe_peers(&suspect.node_id, live, &exclude, PROBES)
        .iter()
        .filter_map(find)
        .collect();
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
    let mut exclude = watchers(suspect, live);
    exclude.push(suspect.node_id.clone()); // ALLOC: one id.
    // ALLOC: the sample, at most SAMPLE leases.
    let sample: Vec<&NodeLease> = probe_peers(me, live, &exclude, SAMPLE)
        .iter()
        .filter_map(|id| live.iter().find(|l| &l.node_id == id))
        .collect();
    let failed = std::thread::scope(|scope| {
        // ALLOC: one thread and one answer a sampled peer, at most SAMPLE.
        let handles: Vec<_> = sample
            .iter()
            .map(|peer| scope.spawn(|| ping.ping(peer).is_none()))
            .collect(); // ALLOC: one handle a sampled peer.
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or(true))
            .filter(|failed| *failed)
            .count()
    });
    stands_down(sample.len(), failed)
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

/// The most peers told at once.
const TELL_WIDTH: usize = 8;

/// Tells every live peer but this node and the dead one that `dead` was
/// judged dead, `TELL_WIDTH` at a time: one small message each, once a
/// verdict, and the verdicts are capped a minute.
fn tell_peers(ping: &dyn Ping, live: &[NodeLease], me: &str, dead: &NodeLease) {
    let peers: Vec<&NodeLease> = live // ALLOC: the live peers, at most max_members.
        .iter()
        .filter(|l| l.node_id != me && l.node_id != dead.node_id)
        .collect();
    for chunk in peers.chunks(TELL_WIDTH) {
        std::thread::scope(|scope| {
            for peer in chunk {
                scope.spawn(move || ping.tell_dead_to(peer, dead));
            }
        });
    }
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
    /// and records it with `revoke_dead`; gives the ids it recorded.
    pub fn act(&self, ping: &dyn Ping, me: &str, suspects: &[String]) -> Vec<String> {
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
            if !is_dead_by_evidence(ping, &live, me, suspect)
                || is_cut_off(ping, &live, me, suspect)
                || answers_now(ping, suspect)
            {
                continue;
            }
            let now = u64::try_from(self.origin.elapsed().as_millis()).unwrap_or(u64::MAX);
            // This node's own count first, with no request; then the
            // cluster's register, so the cap holds across observers.
            if !self
                .spent
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take(now, cap)
                || !self
                    .membership
                    .take_verdict_slot(&format!("{id}#{}", suspect.ephemeral_id), cap)
                    .unwrap_or(false)
            {
                break;
            }
            let outcome = self
                .membership
                .revoke_dead(&suspect.node_id, &suspect.ephemeral_id);
            if matches!(outcome, DeadOutcome::Revoked | DeadOutcome::Finished) {
                recorded.push(id.clone()); // ALLOC: one id a verdict.
                // A node that is alive after all renews at once on this.
                ping.notify_dead(suspect);
                ping.end_calls_to(suspect);
                tell_peers(ping, &live, me, suspect);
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
    use oss_cluster::lease::{LeaseConfig, SystemClock};
    use oss_transport::actions::lease::HeartbeatAck;
    use std::collections::HashSet;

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
        assert!(is_dead_by_evidence(&dead(&["n3"]), &live, &me, suspect));
        // Only this node cannot reach it: the others' probes answer.
        assert!(!is_dead_by_evidence(&dead(&[]), &live, &me, suspect));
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
            !is_dead_by_evidence(&dead(&gone), &live, &me, suspect),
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

    fn membership(n: usize) -> Arc<Membership> {
        let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(1 << 20, 1));
        let mut first = None;
        for i in 0..n {
            let m = Arc::new(
                Membership::new(
                    Arc::clone(&store),
                    "d/",
                    Arc::new(SystemClock),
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
        assert!(judge.act(&blind, &me, &["n3".to_owned()]).is_empty());
        assert!(!revoked(&m, "n3"), "a cut-off observer revokes nobody");
        assert!(blind.told.lock().unwrap().is_empty(), "and tells nobody");
        let fleet = dead(&["n3"]);
        assert_eq!(judge.act(&fleet, &me, &["n3".to_owned()]), vec!["n3"]);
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
    }

    #[test]
    fn a_node_takes_no_more_verdicts_a_minute_than_the_cap() {
        let m = membership(30);
        let judge = Judge::new(Arc::clone(&m));
        let ids: Vec<String> = ["n3", "n4", "n5"].map(str::to_owned).to_vec();
        let recorded = judge.act(&dead(&["n3", "n4", "n5"]), "n0", &ids);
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
        assert!(judge.act(&woke, &me, &["n3".to_owned()]).is_empty());
        assert!(!revoked(&m, "n3"));
    }

    #[test]
    fn the_cap_holds_across_observers_not_once_for_each() {
        let m = membership(30);
        let (first, second) = (Judge::new(Arc::clone(&m)), Judge::new(Arc::clone(&m)));
        let down = dead(&["n3", "n4", "n5"]);
        let all: Vec<String> = ["n3", "n4", "n5"].map(str::to_owned).to_vec();
        let recorded = first.act(&down, "n0", &all);
        assert_eq!(recorded.len(), cap_per_minute(30));
        let left: Vec<String> = all.into_iter().filter(|i| !recorded.contains(i)).collect();
        assert!(
            second.act(&down, "n0", &left).is_empty(),
            "the minute's slots are spent cluster-wide, though this observer spent none"
        );
        assert!(!revoked(&m, &left[0]));
    }
}
