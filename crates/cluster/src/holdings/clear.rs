//! Clearing a lost process's holdings record for its repair
//! (docs/specs/ebs-repair).

use oss_blob::StateStore;
use oss_blob::register::ABSENT_GENERATION;
use oss_format::{HOLDINGS_CHUNKS, holdings_chunk_key, holdings_owner_key};

use super::each::read_each;
use super::{Holdings, HoldingsError, HoldingsResult, decode, read_owner};

impl Holdings {
    /// The process that owns `node`'s record, `None` when it has none: one
    /// read, for a repair coordinator deciding whether a lost process left
    /// a record (docs/specs/ebs-repair).
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Refused`] for a bad base or node id, the store's
    /// error, or [`HoldingsError::Corrupt`].
    pub fn owner(state: &dyn StateStore, base: &str, node: &str) -> HoldingsResult<Option<String>> {
        let key = holdings_owner_key(base, node).map_err(HoldingsError::Refused)?;
        Ok(read_owner(state, &key)?.1)
    }

    /// Clears the record of `node` after process `dead` was lost, for its
    /// repair. When the owner register names another process, the record
    /// is that process's and nothing is deleted. Otherwise the owner
    /// register goes first, at the generation read, so `dead`'s `owned()`
    /// turns false and it can create no chunk; then each chunk `dead` wrote
    /// last whose every shard `repaired` accepts, and each empty chunk, is
    /// deleted at the generation read, so a chunk a process rewrote
    /// meanwhile stays. A chunk another process wrote last goes only while
    /// the owner register, read again after the chunk, is still absent: a
    /// process that claimed relies on the chunks it took over, and an
    /// earlier process's chunk (left when `dead` died before its reconcile
    /// rewrote it) has no claimant. Only after `dead` can no longer write:
    /// its lease revoked or expired.
    ///
    /// # Errors
    ///
    /// As [`Holdings::read`], and the store's error deleting.
    pub fn clear(
        state: &dyn StateStore,
        base: &str,
        node: &str,
        dead: &str,
        repaired: &dyn Fn(&str) -> bool,
    ) -> HoldingsResult<Cleared> {
        // ALLOC: one number a chunk kept, at most HOLDINGS_CHUNKS.
        let mut kept = Vec::new();
        Self::clear_chunks(state, base, node, dead, (repaired, None), &mut kept)
    }

    /// [`Holdings::clear`] over `chunks` alone (every chunk for `None`),
    /// pushing each chunk it keeps onto `kept`: a repair trying again reads
    /// only the chunks an earlier clear kept.
    ///
    /// # Errors
    ///
    /// As [`Holdings::clear`]; [`HoldingsError::Refused`] for a chunk past
    /// the record's.
    pub fn clear_chunks(
        state: &dyn StateStore,
        base: &str,
        node: &str,
        dead: &str,
        (repaired, chunks): Repaired<'_>,
        kept: &mut Vec<usize>,
    ) -> HoldingsResult<Cleared> {
        let owner_key = holdings_owner_key(base, node).map_err(HoldingsError::Refused)?;
        let (owner_generation, owner) = read_owner(state, &owner_key)?;
        let mut cleared = Cleared::default();
        let gone = match owner.as_deref() {
            None => true,
            Some(owner) if owner == dead => state
                .delete(&owner_key, owner_generation)
                .map_err(HoldingsError::Store)?,
            Some(_) => false,
        };
        if !gone {
            cleared.live = true;
            return Ok(cleared);
        }
        let all: Vec<usize>;
        let chunks = match chunks {
            Some(chunks) => chunks,
            None => {
                // ALLOC: one number a chunk, HOLDINGS_CHUNKS.
                all = (0..HOLDINGS_CHUNKS).collect();
                &all
            }
        };
        // ALLOC: one key a chunk, at most HOLDINGS_CHUNKS.
        let keys = chunks
            .iter()
            .map(|&chunk| holdings_chunk_key(base, node, chunk).map_err(HoldingsError::Refused))
            .collect::<HoldingsResult<Vec<String>>>()?;
        // The reads run several at once; each chunk is judged and deleted
        // here, one after another, as its read ends.
        let first_kept = kept.len();
        read_each(state, &keys, &mut |at, current| {
            if current.generation == ABSENT_GENERATION {
                return Ok(());
            }
            let (Some(key), Some(&chunk)) = (keys.get(at), chunks.get(at)) else {
                return Ok(());
            };
            // Only `dead`'s own chunks: a process that claimed after the owner
            // register went may have taken a chunk over (its reconcile
            // rewrites every chunk another process wrote), and relies on it.
            let (writer, names) = decode(&current)?;
            let all = names
                .iter()
                .all(|line| repaired(oss_format::holding_key(line)));
            // An older process's chunk (`dead` died before its reconcile
            // rewrote it) goes too, if nobody has claimed since this read:
            // a process claiming later rewrites the chunk before relying on
            // it, which moves its generation and fails this delete.
            let done = names.is_empty()
                || (all && (writer == Some(dead) || read_owner(state, &owner_key)?.1.is_none()));
            if done
                && state
                    .delete(key, current.generation)
                    .map_err(HoldingsError::Store)?
            {
                cleared.deleted = cleared.deleted.saturating_add(1);
            } else {
                cleared.kept = cleared.kept.saturating_add(1);
                // ALLOC: one number a chunk kept, at most HOLDINGS_CHUNKS.
                kept.push(chunk);
            }
            Ok(())
        })?;
        // In chunk order, whatever order the reads ended in.
        if let Some(new) = kept.get_mut(first_kept..) {
            new.sort_unstable();
        }
        Ok(cleared)
    }
}

/// What [`Holdings::clear_chunks`] counts as repaired, and the chunks it
/// reads (every chunk for `None`).
pub type Repaired<'a> = (&'a dyn Fn(&str) -> bool, Option<&'a [usize]>);

/// What [`Holdings::clear`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Cleared {
    /// Chunks deleted.
    pub deleted: usize,
    /// Chunks kept: a shard not yet repaired, rewritten meanwhile, or
    /// written by a process that claimed the record after the owner went.
    pub kept: usize,
    /// The owner register names a live process: nothing was deleted.
    pub live: bool,
}
