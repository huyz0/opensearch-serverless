//! A restarted process's reconcile of its node's record with the shards it
//! holds on disk (docs/specs/ebs-holdings).

use std::collections::{BTreeMap, BTreeSet};

use oss_blob::register::ABSENT_GENERATION;
use oss_format::{check_holding_line, holding_index, holding_key, holdings_chunk_key};

use super::each::read_each;
use super::summary::{self, NONE};
use super::{Chunk, Holdings, HoldingsError, HoldingsResult, chunk_of, decode, load};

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
    /// Chunks read empty and deleted, so no process writes them again
    /// without the owner check, and their summary bits cleared.
    pub deleted: usize,
}

impl Holdings {
    /// Makes the record name exactly `held`, the shards this process holds
    /// on disk, before the record is shared and before it confirms
    /// anything: takes the summary over (AC-10: one read, one swap), reads
    /// once each chunk it marks, or every chunk when it is not trusted,
    /// [`PARALLEL`](super::each::PARALLEL) at a time (no listing; a chunk
    /// already read by an earlier call is not read again), deletes each
    /// chunk read empty that holds no held shard, and writes each chunk whose set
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
        self.reconcile_dropping(held, &mut |_| true)
    }

    /// As [`Holdings::reconcile`], handing `keep` the lines (with their
    /// index names) of the shards a chunk names and this process does not
    /// hold, before that chunk is written: copies an earlier process
    /// recorded (docs/specs/ebs-accept, EA-vi design). When `keep` answers
    /// false the chunk is left as it is and counted skipped, so a line is
    /// never cleared before the caller has it. A write whose answer is lost,
    /// or a reconcile run again, may hand the same lines again.
    ///
    /// # Errors
    ///
    /// As [`Holdings::reconcile`].
    pub fn reconcile_dropping(
        &mut self,
        held: &[&str],
        keep: &mut dyn FnMut(&[String]) -> bool,
    ) -> HoldingsResult<Reconciled> {
        let mut done = Reconciled::default();
        // By chunk, then shard name, its line.
        // ALLOC: one entry a held shard, the caller's list.
        let mut wanted: BTreeMap<usize, BTreeMap<&str, &str>> = BTreeMap::new();
        for &line in held {
            if check_holding_line(line).is_err() {
                done.refused = done.refused.saturating_add(1);
                continue;
            }
            // ALLOC: one entry a held shard, the caller's list.
            let chunk = wanted.entry(chunk_of(line)).or_default();
            let key = holding_key(line);
            // A shard given twice keeps the line naming its index.
            if holding_index(line).is_some() || !chunk.contains_key(key) {
                // ALLOC: one entry a held shard, the caller's list.
                chunk.insert(key, line);
            }
        }
        let mut wanted_bits = NONE;
        for &chunk in wanted.keys() {
            summary::set(&mut wanted_bits, chunk);
        }
        // Chunks this process wrote before its first reconcile, which no
        // bit marks yet.
        for (&chunk, current) in self
            .chunks
            .get_mut()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
        {
            if decode(current).is_ok_and(|(owner, lines)| {
                owner == Some(self.ephemeral.as_str()) && !lines.is_empty()
            }) {
                summary::set(&mut wanted_bits, chunk);
            }
        }
        let mine = self.take_over(&wanted_bits)?;
        // ALLOC: none: an empty map does not allocate.
        let none = BTreeMap::new();
        // ALLOC: one read buffer, at most the store's `max_value`.
        let mut buf = Vec::new();
        let mut chunks = std::mem::take(self.chunks.get_mut().unwrap_or_else(|p| p.into_inner()));
        // Bits to clear once the chunks are settled.
        let mut drop = NONE;
        let result = (|| {
            // ALLOC: one number a chunk marked or held, at most HOLDINGS_CHUNKS.
            let visit: BTreeSet<usize> = summary::chunks(&mine.before)
                .chain(summary::chunks(&wanted_bits))
                .collect();
            // ALLOC: as above.
            let unread: Vec<usize> = summary::chunks(&mine.before)
                .filter(|chunk| !chunks.contains_key(chunk))
                .collect();
            // ALLOC: one key a chunk unread, at most HOLDINGS_CHUNKS.
            let keys = unread
                .iter()
                .map(|&c| holdings_chunk_key(&self.base, &self.node, c))
                .collect::<Result<Vec<_>, _>>()
                .map_err(HoldingsError::Refused)?;
            read_each(&*self.state, &keys, &mut |at, current| {
                if let Some(&chunk) = unread.get(at) {
                    chunks.insert(chunk, current);
                }
                Ok(())
            })?;
            for chunk in visit {
                let key = holdings_chunk_key(&self.base, &self.node, chunk)
                    .map_err(HoldingsError::Refused)?;
                let current = match chunks.remove(&chunk) {
                    Some(current) => current,
                    // Unmarked when this process took over: absent.
                    None if !summary::has(&mine.before, chunk) => Chunk::default(),
                    None => load(&*self.state, &key, &mut buf)?,
                };
                let want = wanted.get(&chunk).unwrap_or(&none);
                if want.is_empty() {
                    match self.settle_empty(&key, &current) {
                        Settled::Named => {}
                        Settled::Deleted => {
                            summary::set(&mut drop, chunk);
                            done.deleted = done.deleted.saturating_add(1);
                            chunks.insert(chunk, Chunk::default());
                            continue;
                        }
                        Settled::Absent => {
                            // Cleared only after a read of every chunk, and
                            // only when the summary found did not mark it:
                            // an older process may still create a chunk it
                            // marked.
                            if !mine.trusted && !summary::has(&mine.found, chunk) {
                                summary::set(&mut drop, chunk);
                            }
                            chunks.insert(chunk, current);
                            continue;
                        }
                        // Changed since its read: read again next time.
                        Settled::Moved => continue,
                        Settled::Failed(e) => return Err(e),
                    }
                }
                let (added, removed, theirs) = match decode(&current) {
                    Ok((owner, recorded)) => {
                        // ALLOC: the names of one chunk, at most `max_value` bytes.
                        let have: BTreeMap<&str, &str> =
                            recorded.iter().map(|l| (holding_key(l), *l)).collect();
                        // A held shard's index name learnt since is written
                        // too; one recorded and not known now is kept.
                        let named = want.iter().any(|(k, line)| {
                            holding_index(line).is_some() && have.get(k) != Some(line)
                        });
                        (
                            want.keys().filter(|k| !have.contains_key(*k)).count(),
                            have.keys().filter(|k| !want.contains_key(*k)).count(),
                            (owner.is_some_and(|o| o != self.ephemeral) && !have.is_empty())
                                || named,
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
                // ALLOC: the held lines of one chunk, the caller's list.
                let adds: Vec<&str> = want.values().copied().collect();
                // The lines each value about to be replaced names and this
                // process does not hold go to `keep` first: the value read
                // above, or one a conflict read again (another writer's
                // lines included).
                let mut refused = false;
                let mut before = |current: &Chunk| {
                    let Ok((_, recorded)) = decode(current) else {
                        return true;
                    };
                    // ALLOC: the lines a value names and is not held, at most one chunk's.
                    let gone: Vec<String> = recorded
                        .iter()
                        .filter(|l| !want.contains_key(holding_key(l)))
                        // ALLOC: as above.
                        .map(|l| (*l).to_owned())
                        // ALLOC: as above.
                        .collect();
                    refused = !gone.is_empty() && !keep(&gone);
                    !refused
                };
                // The whole set: every recorded name not held goes, whatever
                // the chunk holds when it is written.
                let changed =
                    self.change(&mut chunks, chunk, (&adds, &[]), true, Some(&mut before));
                if refused {
                    done.skipped = done.skipped.saturating_add(1);
                    continue;
                }
                match changed {
                    Ok(true) => {}
                    // Nothing to write (a name the bound leaves out).
                    Ok(false) => continue,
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
        // Kept for a reconcile run again when this one failed.
        self.defer_unmark(&drop);
        result?;
        self.unmark(&NONE)?;
        Ok(done)
    }

    /// A chunk holding no held shard: absent, deleted at the generation
    /// read when another process wrote it naming nothing, or one kept.
    fn settle_empty(&self, key: &str, current: &Chunk) -> Settled {
        if current.generation == ABSENT_GENERATION {
            return Settled::Absent;
        }
        // Only another process's: one this process wrote is fenced already.
        match decode(current) {
            Ok((owner, recorded)) if recorded.is_empty() && owner != Some(self.ephemeral()) => {}
            _ => return Settled::Named,
        }
        match self.state.delete(key, current.generation) {
            Ok(true) => Settled::Deleted,
            Ok(false) => Settled::Moved,
            Err(e) => Settled::Failed(HoldingsError::Store(e)),
        }
    }
}

/// What [`Holdings::settle_empty`] found.
enum Settled {
    Absent,
    Deleted,
    Moved,
    Named,
    Failed(HoldingsError),
}
