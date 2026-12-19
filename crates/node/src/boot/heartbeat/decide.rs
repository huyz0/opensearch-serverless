//! From a silent node to a verdict (spec `docs/specs/lease-heartbeat`): ask
//! the node's other watchers and three peers outside its ring to ping it,
//! check this node is not itself the one cut off, and only then revoke.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use oss_cluster::lease::heartbeat::{answers_heartbeats, probe_peers, watchers, zoned_probe_peers};
use oss_cluster::lease::verdict::{PROBES, Probe, Spent, cap_per_minute, is_dead};
use oss_cluster::lease::{DeadOutcome, Membership};
use oss_format::NodeLease;

use super::ping::Ping;
use super::zone_down::{Standing, standing};
use crate::heartbeat_counts::{HeartbeatCounts, Step};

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
pub fn is_cut_off(
    ping: &dyn Ping,
    live: &[NodeLease],
    me: &str,
    suspect: &NodeLease,
    salt: u64,
) -> bool {
    standing(ping, live, me, suspect, false, salt) == Standing::CutOff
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
    /// The next stand-down sample's salt, from a random start.
    salt: AtomicU64,
    /// Where each judgement's steps are counted.
    counts: Arc<HeartbeatCounts>,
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
            salt: AtomicU64::new(RandomState::new().hash_one(0_u8)),
            counts: Arc::default(),
        }
    }

    /// The judge, counting its judgements' steps into `counts`.
    #[must_use]
    pub fn with_counts(mut self, counts: Arc<HeartbeatCounts>) -> Self {
        self.counts = counts;
        self
    }

    /// The salt of the next stand-down sample: a new one each judgement.
    fn next_salt(&self) -> u64 {
        self.salt.fetch_add(1, Ordering::Relaxed)
    }

    /// Takes a verdict for each of `suspects` that the evidence says is dead
    /// and records it; gives the ids it recorded. The suspect's lease is the
    /// witness: a verdict is recorded only once the lease read shows it
    /// missed two renewals (`Membership::revoke_missed`), and the verdict slot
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
        // Back from an outage no verdict is written: no slot is spent either.
        if suspects.is_empty() || self.membership.in_outage_grace_now() {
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
            self.counts.note(Step::Suspect);
            if !is_dead_by_evidence(ping, &live, me, suspect, zones) {
                continue;
            }
            self.counts.note(Step::DeadByEvidence);
            let judged = standing(ping, &live, me, suspect, zones, self.next_salt());
            if judged == Standing::CutOff {
                self.counts.note(Step::StoodDown);
                continue;
            }
            if answers_now(ping, suspect) {
                self.counts.note(Step::AnsweredNow);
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
                    self.counts.note(Step::Withheld);
                    break;
                }
                self.membership
                    .revoke_dead(&suspect.node_id, &suspect.ephemeral_id)
            } else {
                // The lease this node holds is never newer than the stored
                // one, so while even it has not missed two renewals the
                // stored one has not either (unless a shorter lifetime was
                // stored since: the verdict then waits for the next
                // refresh): judged with no request.
                if !self.membership.missed_renewal(suspect) {
                    self.counts.note(Step::HeldFresh);
                    continue;
                }
                self.counts.note(Step::StoreCheck);
                // Asked only once the lease read shows a missed renewal, so
                // a cut that the suspect's renewals cross spends no slot.
                let outcome = self.membership.revoke_missed(
                    &suspect.node_id,
                    &suspect.ephemeral_id,
                    &mut admit,
                );
                if outcome == DeadOutcome::NotMissed {
                    self.counts.note(Step::NotMissed);
                }
                if outcome == DeadOutcome::Withheld {
                    self.counts.note(Step::Withheld);
                    break;
                }
                outcome
            };
            if matches!(outcome, DeadOutcome::Revoked | DeadOutcome::Finished) {
                self.counts.note(Step::Verdict);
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
#[path = "decide_tests.rs"]
mod tests;
