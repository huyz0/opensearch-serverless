//! Warm spares: holders asked in a commit's first round besides those the
//! rule counts, best effort. A spare's answer changes no verdict and is not
//! waited for; once it confirms, it holds the shard, so a zone lost later
//! leaves the shard already at its copies.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_format::NodeLease;
use oss_transport::actions::copy_confirm::CopyFile;

use super::holder::Answer;
use super::plan::Key;
use super::window::Window;
use super::{CopyGates, GateConfig, ShardGate, lease_of};

/// An index's own spare count, by name and uuid, when it sets one; read
/// with no request (the writer's index cache).
pub type IndexSpares = Box<dyn Fn(&str, &str) -> Option<usize> + Send + Sync>;

impl CopyGates {
    /// Reads each index's own spare count from `spares`; false when set
    /// already.
    pub fn set_index_spares(&self, spares: IndexSpares) -> bool {
        self.rules.spares.set(spares).is_ok()
    }
}

/// The most spares a shard's commit asks.
pub const MAX_SPARES: usize = 2;

/// Up to `spare` of `ranked` that are not `ask`ed, `excluded` or the
/// writer `own`: first one a zone the writer and `ask` do not span, each in
/// its own, then any.
pub(super) fn pick<'a>(
    spare: usize,
    own: &str,
    ranked: &[&'a str],
    ask: &[&NodeLease],
    excluded: &[String],
    leases: &[NodeLease],
) -> Vec<&'a str> {
    let zone = |node: &str| lease_of(leases, node).and_then(NodeLease::zone);
    // ALLOC: one zone a counted holder and the writer, at most the rule's asked.
    let mut spanned: Vec<Option<&str>> = ask.iter().map(|l| l.zone()).collect();
    spanned.push(zone(own));
    let free = |node: &str| {
        node != own
            && lease_of(leases, node).is_some()
            && !ask.iter().any(|l| l.node_id == node)
            && !excluded.iter().any(|e| e == node)
    };
    // ALLOC: at most `spare`, itself at most MAX_SPARES.
    let mut picked: Vec<&'a str> = Vec::with_capacity(spare.min(MAX_SPARES));
    for node in ranked.iter().copied().filter(|n| free(n)) {
        if picked.len() >= spare {
            return picked;
        }
        let z = zone(node);
        if z.is_some() && !spanned.contains(&z) {
            picked.push(node);
            spanned.push(z);
        }
    }
    for node in ranked.iter().copied().filter(|n| free(n)) {
        if picked.len() >= spare {
            break;
        }
        if !picked.contains(&node) {
            picked.push(node);
        }
    }
    picked
}

/// The most spare asks out across a node at once: a quarter of the call
/// slots, though spares take none, so their threads stay few.
pub const SPARES_IN_FLIGHT: usize = super::MAX_IN_FLIGHT / 4;

impl ShardGate {
    /// The spares this shard's commits ask under `config`: its index's own
    /// count when the index cache names one, else the cluster's.
    pub(super) fn spare(&self, config: &GateConfig) -> usize {
        let own = self
            .gates
            .rules
            .spares
            .get()
            .and_then(|spares| spares(&self.index, &self.uuid));
        own.unwrap_or(config.spare).min(MAX_SPARES)
    }

    /// Picks and asks the spares of a commit's first round: up to `spare`
    /// less the shard's spares still out, within the node's budget. A spare
    /// may still be asked as a substitute in a later round while its own
    /// ask is out: the holder copies a set once, so that costs a call only.
    pub(super) fn spares_for(
        &self,
        spare: usize,
        key: Key,
        (ranked, ask, excluded): (&[&str], &[&NodeLease], &[String]),
        leases: &[NodeLease],
        all: &Arc<[CopyFile]>,
        window: Window,
    ) {
        let out = self.spares_out();
        let room = spare.min(MAX_SPARES).saturating_sub(out.len());
        if room == 0 {
            return;
        }
        // ALLOC: the holders skipped, at most the ranking's few and the spares.
        let mut skip = excluded.to_vec();
        skip.extend(out);
        let spares: Vec<NodeLease> = pick(room, &self.gates.node_id, ranked, ask, &skip, leases)
            .into_iter()
            .filter_map(|n| lease_of(leases, n))
            .cloned()
            // ALLOC: at most MAX_SPARES leases.
            .collect();
        self.note_asked(key, spares.iter().map(|l| l.node_id.as_str()));
        self.ask_spares(spares, key, all, window);
    }

    /// The spares with an ask still out, which the next commit does not ask.
    pub(super) fn spares_out(&self) -> Vec<String> {
        // ALLOC: at most MAX_SPARES names.
        self.state().spares.clone()
    }

    /// Asks each of `spares` to keep the commit at `key` on a thread of its
    /// own, not waited for: a refusal cools the holder down, a confirmation
    /// is remembered as any holder's.
    pub(super) fn ask_spares(
        &self,
        spares: Vec<NodeLease>,
        key: Key,
        all: &Arc<[CopyFile]>,
        window: Window,
    ) {
        let Some(me) = self.me.upgrade() else {
            return;
        };
        let g = &self.gates;
        for lease in spares {
            let taken = g
                .spares_out
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                    (n < SPARES_IN_FLIGHT).then(|| n.saturating_add(1))
                })
                .is_ok();
            if !taken {
                g.stats.spares_skipped.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let node = lease.node_id.clone();
            self.state().spares.push(node.clone());
            let gate = Arc::clone(&me);
            let all = Arc::clone(all);
            let spawned = std::thread::Builder::new()
                .name("copy-gate-spare".to_owned())
                .spawn(move || {
                    let answer = gate.ask_as(&lease, key, &all, window, true);
                    gate.spare_answered(&lease.node_id, &answer);
                });
            if spawned.is_ok() {
                g.stats.spares.fetch_add(1, Ordering::Relaxed);
            } else {
                g.stats.spares_skipped.fetch_add(1, Ordering::Relaxed);
                self.spare_answered(&node, &Answer::Busy);
            }
        }
    }

    fn spare_answered(&self, node: &str, answer: &Answer) {
        self.state().spares.retain(|n| n != node);
        self.gates.spares_out.fetch_sub(1, Ordering::SeqCst);
        match answer {
            Answer::Confirmed(_) => {
                self.gates
                    .stats
                    .spares_confirmed
                    .fetch_add(1, Ordering::Relaxed);
            }
            Answer::Refused => self.cool(node),
            Answer::NoSource => {
                self.gates.stats.no_source.fetch_add(1, Ordering::Relaxed);
            }
            Answer::Busy | Answer::Stale => {}
        }
    }
}
