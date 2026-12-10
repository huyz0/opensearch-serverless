//! The checks the simulation runs on every step and now and then: who
//! leads, what was applied, and whether logs match.

use std::collections::BTreeMap;

use super::cluster::Sim;
use crate::command::NodeId;
use crate::raft::Role;

impl Sim {
    /// A message after crossing the wire form, as it will on a network; a
    /// message that does not decode back is a violation.
    pub(super) fn over_the_wire(
        &mut self,
        from: NodeId,
        msg: crate::raft::Msg,
    ) -> Option<crate::raft::Msg> {
        let mut bytes = Vec::new();
        crate::wire::encode_msg(&msg, &mut bytes);
        let back = crate::wire::decode_msg(&bytes);
        if back.is_none() {
            self.violations
                .push(format!("a message from {from} did not decode: {msg:?}"));
        }
        back
    }

    /// The safety checks that need no history: one leader a term, and every
    /// replica applying the same entries.
    pub(super) fn check(&mut self, id: NodeId) {
        let Some(raft) = self.nodes.get(id as usize).and_then(|n| n.raft.as_ref()) else {
            return;
        };
        let mut found = Vec::new();
        if raft.role() == Role::Leader {
            let prior = *self.leaders.entry(raft.term()).or_insert(id);
            if prior != id {
                found.push(format!(
                    "two leaders in term {}: {prior} and {id}",
                    raft.term()
                ));
            }
        }
        let (idx, digest) = (raft.applied_index(), raft.digest());
        if idx > 0 {
            let seen = *self.applied.entry(idx).or_insert(digest);
            if seen != digest {
                found.push(format!("replicas applied different entries at index {idx}"));
            }
        }
        if self.cfg.snapshot_every > 0 && idx > 0 {
            let fp = raft.kv().fingerprint();
            let seen = *self.state_at.entry(idx).or_insert(fp);
            if seen != fp {
                found.push(format!("replicas hold different registers at index {idx}"));
            }
        }
        self.violations.extend(found);
    }

    /// Checks the configurations: a leader has at most one member change
    /// above its commit, no leader was removed by a committed entry, and
    /// replicas that both hold the log to a committed index agree on the
    /// configuration there.
    pub fn check_members(&mut self) {
        let mut found = Vec::new();
        let rafts: Vec<&crate::raft::Raft> =
            self.nodes.iter().filter_map(|n| n.raft.as_ref()).collect();
        for r in &rafts {
            if r.breaches() > 0 {
                found.push(format!("{} let a membership guard breach through", r.id()));
            }
            if *r.members() != r.config_from_log() {
                found.push(format!(
                    "{} runs a configuration its log does not make",
                    r.id()
                ));
            }
            if r.role() == Role::Leader {
                if r.uncommitted_member_entries() > 1 {
                    found.push(format!(
                        "leader {} has two member changes in flight",
                        r.id()
                    ));
                }
                if r.snapshot_index() <= r.commit_index()
                    && r.snapshot_members(r.commit_index())
                        .removed
                        .contains(&r.id())
                {
                    found.push(format!("{} leads after its removal committed", r.id()));
                }
            }
        }
        for (i, a) in rafts.iter().enumerate() {
            for b in rafts.iter().skip(i.saturating_add(1)) {
                let at = a.commit_index().min(b.commit_index());
                if at >= a.snapshot_index() && at >= b.snapshot_index() && at > 0 {
                    let (x, y) = (a.snapshot_members(at), b.snapshot_members(at));
                    if x != y {
                        found.push(format!(
                            "{} and {} disagree on the configuration at {at}: {x:?} / {y:?}",
                            a.id(),
                            b.id()
                        ));
                    }
                }
            }
        }
        self.violations.extend(found);
    }

    /// Checks the change feeds: each replica's changes rise in index, none
    /// is past what it applied, and every replica holding the change of an
    /// index holds the same one.
    pub fn check_feeds(&mut self) {
        let mut seen: BTreeMap<u64, (String, Option<u64>)> = BTreeMap::new();
        let mut found = Vec::new();
        for raft in self.nodes.iter().filter_map(|n| n.raft.as_ref()) {
            let mut last = 0;
            for c in raft.feed_events() {
                if c.index <= last || c.index > raft.applied_index() {
                    found.push(format!(
                        "feed of {} holds index {} after {last}, applied {}",
                        raft.id(),
                        c.index,
                        raft.applied_index()
                    ));
                }
                last = c.index;
                let held = (c.key, c.generation);
                if seen.entry(c.index).or_insert_with(|| held.clone()) != &held {
                    found.push(format!("replicas disagree on the change at index {last}"));
                }
            }
        }
        self.violations.extend(found);
    }

    /// Checks log matching across the live replicas, over the indices
    /// both still hold.
    pub fn check_logs(&mut self) {
        type Held = BTreeMap<u64, (u64, u64)>;
        type Both = (u64, (u64, u64), (u64, u64));
        let logs: Vec<(NodeId, Held)> = self
            .nodes
            .iter()
            .filter_map(|n| n.raft.as_ref())
            .map(|r| {
                let v = (1..=r.last_index())
                    .filter_map(|i| r.entry(i).map(|e| (i, (e.term, e.op.fingerprint()))))
                    .collect();
                (r.id(), v)
            })
            .collect();
        for (i, (a, la)) in logs.iter().enumerate() {
            for (b, lb) in logs.iter().skip(i.saturating_add(1)) {
                // The last shared index where terms agree must agree, with
                // every shared index below it, on the whole entry.
                let shared: Vec<Both> = la
                    .iter()
                    .filter_map(|(k, x)| lb.get(k).map(|y| (*k, *x, *y)))
                    .collect();
                let agree = shared.iter().rposition(|(_, x, y)| x.0 == y.0);
                if let Some(at) = agree
                    && shared
                        .iter()
                        .take(at.saturating_add(1))
                        .any(|(_, x, y)| x != y)
                {
                    self.violations
                        .push(format!("logs of {a} and {b} diverge below index {at}"));
                }
            }
        }
    }
}
