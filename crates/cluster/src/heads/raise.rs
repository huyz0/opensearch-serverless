//! Raising an unowned shard head's term, for an index whose commits a
//! writer did not make (a follow of another cluster's index, ADR 0085):
//! its manifest's term can be past the head's, and a writer taking the
//! head at a lower term would have every publish refused as stale.

use oss_blob::SwapOutcome;
use oss_blob::state::StateStore;
use oss_format::{MAX_SHARD_HEAD_BYTES, ShardHead};

use super::shard_head_key;
use super::store::ShardHeadStore;
use crate::ClusterError;

impl ShardHeadStore {
    /// [`raise_unowned`] over this store's head registers.
    ///
    /// # Errors
    ///
    /// As [`raise_unowned`].
    pub fn raise_unowned(
        &self,
        index: &str,
        shard: u32,
        index_uuid: &str,
        term: i64,
    ) -> Result<(), ClusterError> {
        raise_unowned(&*self.state, &self.base, (index, shard, index_uuid), term)
    }
}

/// Makes the head of shard `shard` of `index` (incarnation `index_uuid`),
/// in the head registers `state` under `base`, at least `term` and unowned,
/// so the next take is past it: one GET, and one conditional create or swap
/// when the head is below. A head at or past `term` is left as it is.
///
/// # Errors
///
/// [`ClusterError::Contended`] when the head is owned (a writer has the
/// shard: nothing is changed under it) or another write moved it first;
/// the store failing; a head that does not parse.
pub fn raise_unowned(
    state: &dyn StateStore,
    base: &str,
    (index, shard, index_uuid): (&str, u32, &str),
    term: i64,
) -> Result<(), ClusterError> {
    let key = shard_head_key(base, index, shard);
    let raised = |term: i64, writers: Vec<String>, sealed: bool| ShardHead {
        // ALLOC: one head a raise.
        index: index.to_owned(),
        shard,
        term,
        owner_node_id: None,
        owner_ephemeral_id: None,
        lease_expires_at_millis: 0,
        // ALLOC: as above.
        index_uuid: Some(index_uuid.to_owned()),
        writers,
        sealed,
    };
    // ALLOC: one head's bytes a raise, at most MAX_SHARD_HEAD_BYTES.
    let mut buf = vec![0u8; MAX_SHARD_HEAD_BYTES];
    let read = state.read(&key, &mut buf)?;
    let outcome = match read {
        // ALLOC: one empty list, which allocates nothing.
        None => state.create(&key, &raised(term, Vec::new(), false).to_bytes()?)?,
        Some(read) => {
            let head = ShardHead::parse(buf.get(..read.len).unwrap_or_default())?;
            // A head an earlier index of the name left: its owner and
            // writers are that index's, so it is replaced, never above
            // its term.
            if head.index_uuid.as_deref().is_some_and(|u| u != index_uuid) {
                let at = head.term.max(term);
                // ALLOC: one empty list, which allocates nothing.
                let fresh = raised(at, Vec::new(), false).to_bytes()?;
                return match state.swap(&key, read.generation, &fresh)? {
                    SwapOutcome::Applied(_) => Ok(()),
                    SwapOutcome::Conflict(_) => Err(ClusterError::Contended),
                };
            }
            if head.term >= term {
                return Ok(());
            }
            if head.owner_node_id.is_some() {
                return Err(ClusterError::Contended);
            }
            state.swap(
                &key,
                read.generation,
                &raised(term, head.writers, head.sealed).to_bytes()?,
            )?
        }
    };
    match outcome {
        SwapOutcome::Applied(_) => Ok(()),
        SwapOutcome::Conflict(_) => Err(ClusterError::Contended),
    }
}
