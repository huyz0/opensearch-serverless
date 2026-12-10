//! Starting a replica from what its disk holds: the newest snapshot and
//! the log after it.

use std::io;

use crate::command::NodeId;
use crate::disk::Disk;
use crate::raft::{Config, Persist, Raft};
use crate::snapshot;
use crate::wal::{Recovered, Wal};

/// Why a replica could not start.
#[derive(Debug)]
pub enum RestoreError {
    /// The disk failed; asking again later may work.
    Io(io::Error),
    /// What the disk holds does not fit together: the replica refuses to
    /// serve it.
    Finding(String),
}

/// What a start needs besides the disk.
pub struct Start<'a> {
    /// This replica.
    pub id: NodeId,
    /// Every voter.
    pub voters: Vec<NodeId>,
    /// The replica's settings.
    pub cfg: Config,
    /// A planted fault: load a snapshot file with no trailer.
    pub trust_torn: bool,
    /// The fingerprint of the registers the group held at an index, when
    /// the caller knows it (a simulation does).
    pub known_state: &'a dyn Fn(u64) -> Option<u64>,
}

/// Builds the replica; if a snapshot replaced the log, writes that down
/// before returning.
///
/// # Errors
/// [`RestoreError`].
pub fn restore(
    disk: &dyn Disk,
    wal: &mut Wal,
    start: Start<'_>,
    recovered: Recovered,
) -> Result<Raft, RestoreError> {
    let Start {
        id,
        voters,
        cfg,
        trust_torn,
        known_state,
    } = start;
    let loaded = snapshot::load_with(disk, cfg.max_bytes, !trust_torn).map_err(RestoreError::Io)?;
    let Recovered {
        hard,
        base,
        mut log,
        ..
    } = recovered;
    let Some(l) = loaded else {
        if base > 0 {
            return Err(RestoreError::Finding(format!(
                "replica {id} lost its snapshot: its log starts after {base}"
            )));
        }
        return Ok(Raft::new(id, voters, cfg, hard, log));
    };
    let idx = l.meta.index;
    if base > idx {
        return Err(RestoreError::Finding(format!(
            "replica {id} has a log from {base} but a snapshot only at {idx}"
        )));
    }
    if known_state(idx).is_some_and(|fp| fp != l.kv.fingerprint()) {
        return Err(RestoreError::Finding(format!(
            "replica {id} loaded a snapshot at {idx} that differs from the state applied there"
        )));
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
        let rebase = Persist {
            seq: 0,
            hard: None,
            truncate_from: None,
            append: Vec::new(),
            rebase: Some(idx),
            snapshot: None,
        };
        wal.write(&rebase)
            .and_then(|()| wal.sync())
            .map_err(|e| RestoreError::Io(io::Error::other(format!("{e:?}"))))?;
    }
    Ok(Raft::new(id, voters, cfg, hard, log).restore(
        idx,
        l.meta.term,
        l.meta.digest,
        l.kv,
        l.meta.members,
    ))
}
