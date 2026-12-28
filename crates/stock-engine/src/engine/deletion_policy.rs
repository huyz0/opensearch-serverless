//! `CombinedDeletionPolicy`: which Lucene commits a stock shard keeps. The
//! newest commit whose operations are all at or below the persisted global
//! checkpoint is the safe commit, the one a copy can recover from without
//! the rest of the group; older ones go. The translog keeps what the safe
//! commit lacks.
//!
//! Java keeps every commit newer than the safe one too, as its commits are
//! flushes. Here a refresh commits as well, so only the safe and the newest
//! commit stay: a shard opens on one of them (`trimUnsafeCommits` rolls
//! back to the safe one), never on one between. A commit a recovery
//! source holds ([`CombinedDeletionPolicy::hold`]) stays too, until
//! released (`acquireIndexCommit` and `releaseCommit`).

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use lucene_index::deletion_policy::{Error, IndexCommit, IndexDeletionPolicy, Result};
use oss_shard_engine::{LOCAL_CHECKPOINT_KEY, MAX_SEQ_NO_KEY, TRANSLOG_UUID_KEY};

use crate::seqno::NO_OPS_PERFORMED;

/// The policy a stock shard's index writer runs, sharing the global
/// checkpoint with the shard and answering the safe commit's local
/// checkpoint back to it.
#[derive(Debug)]
pub struct CombinedDeletionPolicy {
    translog_uuid: String,
    global_checkpoint: Arc<AtomicI64>,
    safe_local_checkpoint: AtomicI64,
    /// The safe commit's generation as of the last consultation.
    safe_generation: AtomicI64,
    /// Held commits by generation, with how many holds each has.
    held: Mutex<BTreeMap<i64, usize>>,
}

impl CombinedDeletionPolicy {
    /// A policy over commits of the translog `translog_uuid`.
    pub fn new(translog_uuid: &str, global_checkpoint: Arc<AtomicI64>) -> Self {
        Self {
            // ALLOC: one id, once a shard opens.
            translog_uuid: translog_uuid.to_owned(),
            global_checkpoint,
            safe_local_checkpoint: AtomicI64::new(NO_OPS_PERFORMED),
            safe_generation: AtomicI64::new(-1),
            held: Mutex::new(BTreeMap::new()),
        }
    }

    /// The safe commit's generation as of the last time the writer
    /// consulted the policy; -1 before it has.
    pub fn safe_generation(&self) -> i64 {
        self.safe_generation.load(Ordering::Acquire)
    }

    /// Keeps the commit of `generation` until as many
    /// [`CombinedDeletionPolicy::release`]s.
    pub fn hold(&self, generation: i64) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        let count = held.entry(generation).or_insert(0);
        *count = count.saturating_add(1);
    }

    /// Gives back one hold on `generation`; answers whether it was the
    /// last, after which the next consultation may delete the commit.
    pub fn release(&self, generation: i64) -> bool {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        match held.get_mut(&generation) {
            Some(count) if *count > 1 => {
                *count = count.saturating_sub(1);
                false
            }
            Some(_) => {
                held.remove(&generation);
                true
            }
            None => false,
        }
    }

    /// The safe commit's local checkpoint as of the last time the writer
    /// consulted the policy: the translog keeps every operation above it.
    pub fn safe_local_checkpoint(&self) -> i64 {
        self.safe_local_checkpoint.load(Ordering::Acquire)
    }
}

pub(super) fn user_value<'c>(commit: &'c IndexCommit, key: &str) -> Option<&'c str> {
    commit
        .user_data()
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

pub(super) fn number(commit: &IndexCommit, key: &str) -> Result<i64> {
    user_value(commit, key)
        .and_then(|v| v.parse::<i64>().ok())
        .ok_or_else(|| {
            // ALLOC: error path; one message.
            Error::IllegalState(format!(
                "commit {} has no number at [{key}]",
                commit.segments_file_name()
            ))
        })
}

/// `indexOfKeptCommits`, the safe commit's position: commits are oldest
/// first. A commit of another
/// translog, and every older one, is not this shard's history; with no
/// safe commit (one recovered from elsewhere) the oldest stays.
pub(super) fn index_of_kept_commits(
    commits: &[IndexCommit],
    translog_uuid: &str,
    global_checkpoint: i64,
) -> Result<usize> {
    for (i, commit) in commits.iter().enumerate().rev() {
        if user_value(commit, TRANSLOG_UUID_KEY) != Some(translog_uuid) {
            return Ok(i.saturating_add(1).min(commits.len().saturating_sub(1)));
        }
        if number(commit, MAX_SEQ_NO_KEY)? <= global_checkpoint {
            return Ok(i);
        }
    }
    Ok(0)
}

/// `Store.findSafeIndexCommit`: the local checkpoint and max sequence
/// number of the commit in `dir` that is safe at `global_checkpoint`, or
/// `None` when no commit holds only operations at or below it.
///
/// # Errors
///
/// A commit that does not read or lacks the sequence number keys.
pub fn find_safe_commit(
    dir: &dyn lucene_store::Directory,
    global_checkpoint: i64,
) -> std::result::Result<Option<(i64, i64)>, super::EngineError> {
    let corrupt = |e: &dyn std::fmt::Display| super::EngineError::Corrupted(e.to_string());
    let commits = lucene_index::index_file_deleter::list_commits(dir).map_err(|e| corrupt(&e))?;
    let Some(newest) = commits.last() else {
        return Ok(None);
    };
    let Some(translog_uuid) = user_value(newest, TRANSLOG_UUID_KEY) else {
        return Ok(None);
    };
    let kept = index_of_kept_commits(&commits, translog_uuid, global_checkpoint)
        .map_err(|e| corrupt(&e))?;
    let Some(safe) = commits.get(kept) else {
        return Ok(None);
    };
    let max_seq_no = number(safe, MAX_SEQ_NO_KEY).map_err(|e| corrupt(&e))?;
    if max_seq_no > global_checkpoint {
        return Ok(None);
    }
    let local_checkpoint = number(safe, LOCAL_CHECKPOINT_KEY).map_err(|e| corrupt(&e))?;
    Ok(Some((local_checkpoint, max_seq_no)))
}

impl IndexDeletionPolicy for CombinedDeletionPolicy {
    fn on_init(&self, commits: &mut [IndexCommit]) -> Result<()> {
        if commits.is_empty() {
            return Ok(());
        }
        self.on_commit(commits)
    }

    fn on_commit(&self, commits: &mut [IndexCommit]) -> Result<()> {
        let global_checkpoint = self.global_checkpoint.load(Ordering::Acquire);
        let kept = index_of_kept_commits(commits, &self.translog_uuid, global_checkpoint)?;
        let Some(safe) = commits.get(kept) else {
            return Ok(());
        };
        let safe_local_checkpoint = number(safe, LOCAL_CHECKPOINT_KEY)?;
        let safe_generation = safe.generation();
        let newest = commits.len().saturating_sub(1);
        let held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        for (i, commit) in commits.iter_mut().enumerate() {
            if i != kept && i != newest && !held.contains_key(&commit.generation()) {
                commit.delete();
            }
        }
        drop(held);
        self.safe_local_checkpoint
            .store(safe_local_checkpoint, Ordering::Release);
        self.safe_generation
            .store(safe_generation, Ordering::Release);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
