//! The gate's let-go (docs/specs/ebs-disk-weights): after a commit's swap
//! applied, each holder the gate remembers but did not ask for that commit
//! is told once to let go of every set below its generation, and then
//! forgotten. Without it a holder no longer picked (its disk filled, the
//! ranking moved) keeps its last set until a drain or a repair. The nodes
//! a takeover copied from are told the same after its first publish,
//! unless asked for it (docs/specs/ebs-accept, EA-vi-b1). It also
//! keeps the holders that confirmed the last commit found enough, which
//! its manifest names (ADR 0907).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use oss_transport::actions::copy_confirm::CopyConfirmRequest;

use super::ShardGate;
use oss_format::MAX_HOLDERS;
use oss_writer::publish::GateVerdict;

use super::plan::Key;

/// How long a commit's releases are waited for, all of them together, on
/// the publishing thread: the writer does not read the answers, and a
/// release lost leaves only a set until per-node GC.
pub(super) const RELEASE_WAIT: Duration = Duration::from_millis(250);

impl ShardGate {
    /// Answers enough for the commit at `key`, noting the holders that
    /// `confirmed` it (node, ephemeral id) for its manifest (ADR 0907).
    pub(super) fn enough(&self, key: Key, confirmed: &[(String, String)]) -> GateVerdict {
        // ALLOC: at most MAX_HOLDERS names, once a round found enough.
        let names = confirmed.iter().take(MAX_HOLDERS).map(|(n, _)| n.clone());
        let mut state = self.state();
        state.confirmed = Some((key, names.collect()));
        state.enough_at = Some(key);
        GateVerdict::Enough
    }

    /// The holders that confirmed the commit at `key` in the round that
    /// found it enough, for a shard on node disks; empty otherwise (a
    /// hybrid commit's manifest stays as it was).
    pub(super) fn confirmed_by(&self, key: Key) -> Vec<String> {
        if !self.on_disks() {
            return Vec::new();
        }
        let mut state = self.state();
        match state.confirmed.take() {
            Some((at, names)) if at == key => names,
            other => {
                // Another commit's: kept for it.
                state.confirmed = other;
                Vec::new()
            }
        }
    }

    /// The settings a commit's round runs under; forgets the holders an
    /// earlier round confirmed, so only a round that finds this commit
    /// enough names any (a round cut short after it, by a pack deadline,
    /// never hands them to a later commit over the same generation).
    pub(super) fn round_config(&self) -> super::GateConfig {
        {
            let mut state = self.state();
            state.confirmed = None;
            state.enough_at = None;
        }
        self.config()
    }

    /// Notes that `nodes` were asked for the commit at `key`: none of them
    /// is released after it.
    pub(super) fn note_asked<'a>(&self, key: Key, nodes: impl IntoIterator<Item = &'a str>) {
        let mut state = self.state();
        if state.asked.as_ref().is_none_or(|(k, _)| *k != key) {
            // ALLOC: none until a holder is noted.
            state.asked = Some((key, Vec::new()));
        }
        if let Some((_, asked)) = state.asked.as_mut() {
            for node in nodes {
                if !asked.iter().any(|n| n == node) {
                    // ALLOC: one name a holder asked for the key, at most
                    // the ranking's few over two rounds.
                    asked.push(node.to_owned());
                }
            }
        }
    }

    /// The commit at `key` was published: tells each remembered holder
    /// that was not asked for it, and does not hold it, to let go of what
    /// it keeps below `key`'s generation, and so each node a takeover
    /// copied from and this commit did not ask. Nothing when the gate asked
    /// nobody for `key` (a gate off, or a commit it never saw).
    pub(super) fn release_after(&self, key: Key) {
        let gone: Vec<String> = {
            let mut state = self.state();
            // A shard on node disks has no bucket copy to fall back on: what
            // it let go of is released only after a round that found this
            // commit enough, never after one a gate in observe mode let by.
            if self.on_disks() && state.enough_at.take() != Some(key) {
                return;
            }
            let Some((_, asked)) = state.asked.take().filter(|(k, _)| *k == key) else {
                return;
            };
            let (gone, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut state.remembered)
                .into_iter()
                .partition(|(node, held)| held.key != key && !asked.contains(node));
            state.remembered = stay;
            let mut gone: Vec<String> = gone.into_iter().map(|(node, _)| node).collect();
            // The nodes a takeover copied from, its first publish now.
            for node in std::mem::take(&mut state.taken_from) {
                if !asked.contains(&node) && !gone.contains(&node) {
                    // ALLOC: one name a source, at most MAX_CONFIRM_SOURCES.
                    gone.push(node);
                }
            }
            gone
        };
        if gone.is_empty() {
            return;
        }
        let g = &self.gates;
        let leases = g.leases.current();
        let Some(deadline) = Instant::now().checked_add(RELEASE_WAIT) else {
            return;
        };
        for node in gone {
            if Instant::now() >= deadline {
                break;
            }
            // A node with no lease now: its process is gone; repair clears it.
            let Some(lease) = leases.iter().find(|l| l.node_id == node && !l.revoked) else {
                continue;
            };
            let Some(_slot) = g.slots.take(deadline) else {
                continue;
            };
            let request = CopyConfirmRequest {
                parent: oss_transport::stream::TaskId::default(),
                // ALLOC: one uuid a release.
                index_uuid: self.uuid.clone(),
                index_name: None,
                shard: self.shard,
                term: key.0,
                generation: key.1,
                base: None,
                files: Vec::new(),
                release: true,
                deadline_millis: None,
                bulk: false,
                sources: Vec::new(),
                claim: false,
            };
            // The answer is not read (a holder answers a release with its
            // process id, which says nothing of a copy): never retried.
            let _ = g.link.confirm(lease, &request, deadline);
            g.stats.released.fetch_add(1, Ordering::Relaxed);
        }
    }
}
