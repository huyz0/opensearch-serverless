//! The simulated host's snapshot handling: writing a snapshot when enough
//! was applied, cutting the log once it is durable, sending and receiving
//! pieces, and starting a replica from its newest snapshot.

use std::collections::BTreeMap;

use super::cluster::{Event, Node, Sim, SnapBug};
use crate::command::NodeId;
use crate::raft::{Config, Input, Msg, Persist, Raft, SnapWrite};
use crate::snapshot::{self, Meta};
use crate::wal::Recovered;

/// What a replica's start needs besides its disk.
pub(super) struct Start<'a> {
    pub id: NodeId,
    pub voters: Vec<NodeId>,
    pub cfg: Config,
    pub bug: SnapBug,
    pub state_at: &'a BTreeMap<u64, u64>,
}

/// Builds a replica from what its disk holds. `Err(true)` is a disk error
/// to retry later, `Err(false)` a finding recorded as a violation.
pub(super) fn restore(
    node: &mut Node,
    start: Start<'_>,
    recovered: Recovered,
    violations: &mut Vec<String>,
) -> Result<Raft, bool> {
    let Start {
        id,
        voters,
        cfg,
        bug,
        state_at,
    } = start;
    let disk = node.disk.clone();
    let loaded = snapshot::load_with(
        disk.as_ref(),
        cfg.max_bytes,
        bug != SnapBug::TrustTornSnapshot,
    )
    .map_err(|_| true)?;
    let Recovered {
        hard,
        base,
        mut log,
        ..
    } = recovered;
    let Some(l) = loaded else {
        if base > 0 {
            violations.push(format!(
                "replica {id} lost its snapshot: its log starts after {base}"
            ));
            return Err(false);
        }
        return Ok(Raft::new(id, voters, cfg, hard, log));
    };
    let idx = l.meta.index;
    if base > idx {
        violations.push(format!(
            "replica {id} has a log from {base} but a snapshot only at {idx}"
        ));
        return Err(false);
    }
    if state_at
        .get(&idx)
        .is_some_and(|fp| *fp != l.kv.fingerprint())
    {
        violations.push(format!(
            "replica {id} loaded a snapshot at {idx} that differs from the state applied there"
        ));
        return Err(false);
    }
    let last = base.saturating_add(u64::try_from(log.len()).unwrap_or(u64::MAX));
    let held = idx == base
        || (idx <= last
            && usize::try_from(idx.saturating_sub(base).saturating_sub(1))
                .ok()
                .and_then(|at| log.get(at))
                .is_some_and(|e| e.term == l.meta.term));
    if held {
        log.retain(|e| e.index > idx);
    } else {
        log.clear();
        let wal = node.wal.as_mut().ok_or(true)?;
        let rebase = Persist {
            seq: 0,
            hard: None,
            truncate_from: None,
            append: Vec::new(),
            rebase: Some(idx),
            snapshot: None,
        };
        if wal.write(&rebase).is_err() || wal.sync().is_err() {
            return Err(true);
        }
    }
    Ok(Raft::new(id, voters, cfg, hard, log).restore(idx, l.meta.term, l.meta.digest, l.kv))
}

impl Sim {
    /// Writes a snapshot when enough was applied since the last.
    pub(super) fn maybe_snapshot(&mut self, id: NodeId) {
        let every = self.cfg.snapshot_every;
        let bug = self.cfg.snap_bug;
        if every == 0 {
            return;
        }
        let Some(node) = self.nodes.get_mut(id as usize) else {
            return;
        };
        let Some(raft) = node.raft.as_mut() else {
            return;
        };
        let (index, term, digest) = raft.snapshot_point();
        if node.snapping.is_some() || index < raft.snapshot_index().saturating_add(every) {
            return;
        }
        let meta = Meta {
            index,
            term,
            digest,
        };
        let mut failed = snapshot::write(node.disk.as_ref(), meta, raft.kv(), false).is_err();
        node.snapping = Some(index);
        if !failed && bug == SnapBug::CompactBeforeDurable {
            raft.compact(index);
            failed = node
                .wal
                .as_mut()
                .is_some_and(|w| w.compact_to(index).is_err());
        }
        let epoch = node.epoch;
        if failed {
            self.fail_stop(id);
            return;
        }
        let (lo, hi) = self.cfg.fsync;
        let d = self.rng.range(lo, hi);
        self.schedule(
            d,
            Event::SnapDone {
                node: id,
                epoch,
                index,
            },
        );
    }

    /// The snapshot at `index` was written: sync it, then the log it
    /// covers can go.
    pub(super) fn snapshot_durable(&mut self, id: NodeId, epoch: u64, index: u64) {
        let Some(node) = self.nodes.get_mut(id as usize) else {
            return;
        };
        if node.epoch != epoch {
            return;
        }
        let (Some(raft), Some(wal)) = (node.raft.as_mut(), node.wal.as_mut()) else {
            return;
        };
        node.snapping = None;
        if index <= raft.snapshot_index() {
            // An installed snapshot already covers it.
            return;
        }
        let disk = node.disk.clone();
        let ok = snapshot::make_durable(disk.as_ref(), index).is_ok() && {
            raft.compact(index);
            wal.compact_to(index).is_ok() && snapshot::prune(disk.as_ref(), index).is_ok()
        };
        if ok {
            self.taken = self.taken.saturating_add(1);
        } else {
            self.fail_stop(id);
        }
    }

    /// Reads the next piece of the snapshot at `index` and sends it.
    pub(super) fn send_snapshot_chunk(
        &mut self,
        id: NodeId,
        to: NodeId,
        (term, index, snap_term): (u64, u64, u64),
        offset: u64,
    ) {
        let Some(node) = self.nodes.get(id as usize) else {
            return;
        };
        let max = self.cfg.snapshot_chunk;
        if let Ok((data, done)) = snapshot::read_chunk(node.disk.as_ref(), index, offset, max) {
            let msg = Msg::SnapChunk {
                term,
                index,
                snap_term,
                offset,
                data,
                done,
            };
            self.net_send(id, to, msg);
        }
    }

    /// Writes a received piece; false if the disk failed and the replica
    /// stopped.
    pub(super) fn write_snapshot_piece(&mut self, id: NodeId, w: &SnapWrite) -> bool {
        let Some(node) = self.nodes.get(id as usize) else {
            return false;
        };
        if snapshot::write_chunk(node.disk.as_ref(), w.index, w.offset, &w.data).is_err() {
            self.fail_stop(id);
            return false;
        }
        true
    }

    /// The last piece arrived: load the file and hand it to the replica.
    pub(super) fn finish_snapshot_install(&mut self, id: NodeId, index: u64) {
        let Some(node) = self.nodes.get(id as usize) else {
            return;
        };
        let max = self.cfg.raft.max_bytes;
        let Ok(loaded) = snapshot::finish(node.disk.as_ref(), index, max) else {
            self.fail_stop(id);
            return;
        };
        // A bad file is left: the leader starts the transfer again.
        let Some(l) = loaded else {
            self.step(id, Input::InstallFailed { index });
            return;
        };
        self.installed = self.installed.saturating_add(1);
        self.step(
            id,
            Input::Installed {
                index: l.meta.index,
                term: l.meta.term,
                digest: l.meta.digest,
                kv: l.kv,
            },
        );
        let Some(node) = self.nodes.get_mut(id as usize) else {
            return;
        };
        let (Some(raft), Some(wal)) = (node.raft.as_ref(), node.wal.as_mut()) else {
            return;
        };
        let at = raft.snapshot_index();
        let done = wal.compact_to(at).is_ok() && snapshot::prune(node.disk.as_ref(), at).is_ok();
        if !done {
            self.fail_stop(id);
        }
    }
}
