//! A restarted process's reconcile of its node's record with the shards it
//! holds on disk (docs/specs/ebs-holdings).

use std::collections::{BTreeMap, BTreeSet};

use oss_format::{HOLDINGS_CHUNKS, check_holding_name, holdings_chunk_key};

use super::{Holdings, HoldingsError, HoldingsResult, chunk_of, decode, load};

/// What a reconcile changed.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// Shards held on disk that the record did not name.
    pub added: usize,
    /// Shards the record named that are not held.
    pub removed: usize,
    /// Chunks written: those whose set changed, and those naming a shard
    /// that an earlier process wrote, rewritten under this one's name.
    pub written: usize,
    /// Chunks left as they were because they do not decode or the held
    /// set does not fit one: they may name shards not held, or miss held
    /// shards a holder could not record (and so never confirmed) either.
    pub skipped: usize,
    /// Held names the record cannot hold, left out.
    pub refused: usize,
}

impl Holdings {
    /// Makes the record name exactly `held`, the shards this process holds
    /// on disk, before the record is shared and before it confirms
    /// anything: reads every chunk once (no listing; a chunk already read
    /// by an earlier call is not read again) and writes each chunk whose set
    /// differs, or that names a shard and an earlier process wrote, so that
    /// process can no longer change it. A process that crashed between
    /// dropping a copy and recording it, or between keeping one and
    /// recording it, leaves a record this corrects. Each chunk is written
    /// toward its whole held set, so a chunk changed between its read and
    /// its write still ends naming every held shard.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Fenced`] when another process claimed the record,
    /// and the store's errors, as [`Holdings::apply`]. The chunks before the
    /// failing one stay written, and the reconcile may run again.
    pub fn reconcile(&mut self, held: &[&str]) -> HoldingsResult<Reconciled> {
        let mut done = Reconciled::default();
        // ALLOC: one entry a held shard, the caller's list.
        let mut wanted: BTreeMap<usize, BTreeSet<&str>> = BTreeMap::new();
        for &shard in held {
            if check_holding_name(shard).is_err() {
                done.refused = done.refused.saturating_add(1);
                continue;
            }
            wanted.entry(chunk_of(shard)).or_default().insert(shard);
        }
        let none = BTreeSet::new();
        // ALLOC: one read buffer, at most the store's `max_value`.
        let mut buf = Vec::new();
        let mut chunks = std::mem::take(self.chunks.get_mut().unwrap_or_else(|p| p.into_inner()));
        let result = (|| {
            for chunk in 0..HOLDINGS_CHUNKS {
                let key = holdings_chunk_key(&self.base, &self.node, chunk)
                    .map_err(HoldingsError::Refused)?;
                let current = match chunks.remove(&chunk) {
                    Some(current) => current,
                    None => load(&*self.state, &key, &mut buf)?,
                };
                let want = wanted.get(&chunk).unwrap_or(&none);
                let (added, removed, theirs) = match decode(&current) {
                    Ok((owner, recorded)) => {
                        // ALLOC: the names of one chunk, at most `max_value` bytes.
                        let have: BTreeSet<&str> = recorded.iter().copied().collect();
                        (
                            want.difference(&have).count(),
                            have.difference(want).count(),
                            owner.is_some_and(|o| o != self.ephemeral) && !have.is_empty(),
                        )
                    }
                    Err(_) => {
                        chunks.insert(chunk, current);
                        done.skipped = done.skipped.saturating_add(1);
                        continue;
                    }
                };
                chunks.insert(chunk, current);
                if added == 0 && removed == 0 && !theirs {
                    continue;
                }
                // ALLOC: the held names of one chunk, the caller's list.
                let adds: Vec<&str> = want.iter().copied().collect();
                // The whole set: every recorded name not held goes, whatever
                // the chunk holds when it is written.
                match self.change(&mut chunks, chunk, &adds, &[], true) {
                    Ok(()) => {}
                    Err(HoldingsError::Full | HoldingsError::Corrupt(_)) => {
                        done.skipped = done.skipped.saturating_add(1);
                        continue;
                    }
                    Err(e) => return Err(e),
                }
                done.added = done.added.saturating_add(added);
                done.removed = done.removed.saturating_add(removed);
                done.written = done.written.saturating_add(1);
            }
            Ok(())
        })();
        *self.chunks.get_mut().unwrap_or_else(|p| p.into_inner()) = chunks;
        result.map(|()| done)
    }
}
