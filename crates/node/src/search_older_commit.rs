//! A search of a shard on node disks that no holder answered, while the
//! shard was open on an older commit than the newest (docs/specs/ebs-accept
//! EA-vi-e): holders keep two generations, so a reader that fell behind can
//! lose every holder of its commit. The search is asked once more on the
//! newest commit; a failure on the older one is counted apart from the
//! newest commit's.

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_reader::failure::SearchError;

use super::open_shard::{into_error, set_key};
use super::shard_query::ShardQuery;
use super::{Held, SearchService};
use crate::local_copy::OlderCommit;

/// Runs `again` once on what `reopen` found when `error` is no holder
/// answering. `reopen` gives the newest commit's shard when it is not the
/// one that failed, `None` when it is the same commit (nothing newer to
/// ask), or the error that reading it ended in (the original is answered then). `count` is told each step.
pub(super) fn retry_on_newest<H, T>(
    error: Box<SearchError>,
    reopen: impl FnOnce() -> Result<Option<H>, Box<SearchError>>,
    again: impl FnOnce(H) -> Result<T, Box<SearchError>>,
    count: &dyn Fn(OlderCommit),
) -> Result<T, Box<SearchError>> {
    if !error.is_no_holder() {
        return Err(error);
    }
    let newest = match reopen() {
        Ok(Some(newest)) => newest,
        Ok(None) => return Err(error),
        // A newest commit that cannot be read does not turn the failure
        // the caller saw into another.
        Err(_) => return Err(error),
    };
    count(OlderCommit::Unanswered);
    let answered = again(newest)?;
    count(OlderCommit::Answered);
    Ok(answered)
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Runs `again` on the newest commit of shard `shard` of `index` when
    /// `error` is a read no holder of `held`'s commit answered and a newer
    /// commit exists; `error` itself otherwise. At most one look a second for a shard, none
    /// while its holders just all failed on the transport, nor on a node
    /// keeping no local copies.
    pub(super) fn retry_older(
        &self,
        held: &Arc<Held<S>>,
        (index, shard): (&str, u32),
        error: Box<SearchError>,
        again: impl FnOnce(Arc<Held<S>>) -> Result<ShardQuery<S>, Box<SearchError>>,
    ) -> Result<ShardQuery<S>, Box<SearchError>> {
        let Some(copies) = self.local_copies() else {
            return Err(error);
        };
        // ALLOC: one shard name a failed search.
        if !copies.older_retry_due(&format!("{index}/{shard}")) {
            return Err(error);
        }
        let reopen = || self.reopen_newest(held, index, shard);
        retry_on_newest(error, reopen, again, &|what| copies.note_older_commit(what))
    }
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// For a search that handles its own failures: the newest commit's open
    /// of shard `shard` of `index` when `error` is a read no holder of
    /// `held`'s commit answered and a newer commit exists (counted as an
    /// older-commit 503); `None` otherwise, under the same limits as
    /// [`Self::retry_older`].
    pub(super) fn newer_after(
        &self,
        held: &Arc<Held<S>>,
        (index, shard): (&str, u32),
        error: &SearchError,
    ) -> Option<Arc<Held<S>>> {
        if !error.is_no_holder() {
            return None;
        }
        let copies = self.local_copies()?;
        // ALLOC: one shard name a failed search.
        if !copies.older_retry_due(&format!("{index}/{shard}")) {
            return None;
        }
        let newest = self.reopen_newest(held, index, shard).ok()??;
        copies.note_older_commit(OlderCommit::Unanswered);
        Some(newest)
    }

    /// Counts a search the newest commit answered after its older one failed.
    pub(super) fn older_answered(&self) {
        if let Some(copies) = self.local_copies() {
            copies.note_older_commit(OlderCommit::Answered);
        }
    }

    /// Lets go of `held` if it is still the shard's open, and opens the
    /// shard again: the newest commit's open when it is not `held`'s commit.
    fn reopen_newest(
        &self,
        held: &Arc<Held<S>>,
        index: &str,
        shard: u32,
    ) -> Result<Option<Arc<Held<S>>>, Box<SearchError>> {
        let key = set_key(index, shard);
        let stale = {
            let mut set = self.lock();
            let ours = set.peek(&key).is_some_and(|open| Arc::ptr_eq(open, held));
            ours.then(|| set.release(&key)).flatten()
        };
        // The stale open goes once the set's lock is released.
        drop(stale);
        let newest = self
            .open_shard_ahead(index, shard, false, oss_reader::ReadAhead::default())
            .map_err(into_error)?;
        Ok((newest.stage != held.stage).then_some(newest))
    }
}

#[cfg(test)]
#[path = "search_older_commit_tests.rs"]
mod tests;
