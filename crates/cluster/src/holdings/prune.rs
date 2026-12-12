//! A running process taking the lines of shards it no longer holds off its
//! node's record (docs/specs/ebs-node-gc).

use oss_format::holding_key;

use super::{Holdings, HoldingsError, HoldingsResult, decode};

impl Holdings {
    /// Removes, from every chunk this process has read, the lines whose
    /// shard `held` says this node no longer holds, and returns about how
    /// many it removed (a write retried after a lost answer may count
    /// fewer or more). Each chunk is decided and written under the lock a
    /// confirmation's add takes, one chunk a lock hold: a shard `held`
    /// answers for is either kept, or its add runs after the write and
    /// records it again. `held` is called under that lock, so it must not
    /// write the record. A chunk never read is left (the reconcile at a
    /// restart reads them all); one that does not decode, or whose write
    /// would not fit, is left too.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Fenced`] when another process claimed the record,
    /// and the store's errors, as [`Holdings::apply`]; the chunks before
    /// the failing one stay written.
    pub fn prune(&self, held: &dyn Fn(&str) -> bool) -> HoldingsResult<usize> {
        let mut order: Vec<usize> = self
            .chunks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .keys()
            .copied()
            // ALLOC: one index a chunk read, at most the record's chunks.
            .collect();
        order.sort_unstable();
        let mut removed = 0usize;
        for chunk in order {
            let mut chunks = self
                .chunks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(current) = chunks.get(&chunk) else {
                continue;
            };
            let Ok((_, lines)) = decode(current) else {
                continue;
            };
            let gone: Vec<String> = lines
                .iter()
                .map(|line| holding_key(line))
                .filter(|shard| !held(shard))
                .map(str::to_owned)
                // ALLOC: the names of one chunk, at most `max_value` bytes.
                .collect();
            if gone.is_empty() {
                continue;
            }
            // ALLOC: one borrowed name a line removed, as above.
            let names: Vec<&str> = gone.iter().map(String::as_str).collect();
            match self.change(&mut chunks, chunk, (&[], &names), false, None) {
                Ok(true) => removed = removed.saturating_add(gone.len()),
                Ok(false) | Err(HoldingsError::Full | HoldingsError::Corrupt(_)) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(removed)
    }
}
