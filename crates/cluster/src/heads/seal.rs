//! A shard's seal for a move to another serverless cluster, kept in its
//! head: set by the owner once every write it acknowledged is published,
//! kept by every later take of the same incarnation, and cleared by the
//! owner when the move is called off.

use oss_blob::register::SwapOutcome;

use super::shard_head_key;
use super::store::ShardHeadStore;
use crate::ClusterError;

/// What a seal swap found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sealing {
    /// The head now says `sealed` as asked (it may have said so already).
    Done,
    /// The head does not name this process at the term for the incarnation,
    /// or it moved under the swap: nothing was written.
    NotOwned,
    /// The shard is a bucket's member, whose seal is not in a head.
    Bucketed,
}

impl ShardHeadStore {
    /// Sets the head's seal to `sealed` while it names this process
    /// (`owner`, as node and ephemeral id) at `term` for incarnation
    /// `index_uuid`: a read and, unless it says so already, one conditional
    /// swap. The caller publishes everything it acknowledged first and
    /// takes no write between that and this.
    ///
    /// # Errors
    ///
    /// The store failing, or a head that does not parse.
    pub fn seal(
        &self,
        (index, shard): (&str, u32),
        owner: (&str, &str),
        term: i64,
        index_uuid: &str,
        sealed: bool,
    ) -> Result<Sealing, ClusterError> {
        if self.member_of(index, shard, Some(index_uuid))?.is_some() {
            return Ok(Sealing::Bucketed);
        }
        let key = shard_head_key(&self.base, index, shard);
        let Some((generation, current)) = self.read_raw(&key)? else {
            return Ok(Sealing::NotOwned);
        };
        if current.term != term
            || !current.owned_by(owner.0, owner.1)
            || current.index_uuid.as_deref() != Some(index_uuid)
        {
            return Ok(Sealing::NotOwned);
        }
        if current.sealed == sealed {
            return Ok(Sealing::Done);
        }
        let mut next = current;
        next.sealed = sealed;
        Ok(
            match self.state.swap(&key, generation, &next.to_bytes()?)? {
                SwapOutcome::Applied(_) => Sealing::Done,
                SwapOutcome::Conflict(_) => Sealing::NotOwned,
            },
        )
    }
}
