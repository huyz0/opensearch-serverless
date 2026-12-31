//! A shard's seal for a move to another serverless cluster, kept in its
//! head: set by the owner once every write it acknowledged is published,
//! kept by every later take of the same incarnation, and cleared by the
//! owner when the move is called off.

use oss_blob::register::SwapOutcome;

use super::shard_head_key;
use super::store::ShardHeadStore;
use crate::ClusterError;

/// What a seal swap found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sealing {
    /// The head now says `sealed` as asked (it may have said so already).
    Done,
    /// The head does not name this process at the term for the incarnation,
    /// or it moved under the swap: nothing was written.
    NotOwned,
    /// The shard is a member of `bucket`, whose head names this process at
    /// the term: its seal is kept in the member's entry of the bucket's
    /// manifest, not in a head.
    Bucketed {
        /// The bucket's id.
        bucket: String,
    },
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
        if let Some(member) = self.member_of(index, shard, Some(index_uuid))? {
            let holds = self
                .read_member(&member, index, shard)?
                .is_some_and(|head| head.term == term && head.owned_by(owner.0, owner.1));
            return Ok(if holds {
                Sealing::Bucketed {
                    // ALLOC: one bucket id a member's seal.
                    bucket: member.bucket_id().to_owned(),
                }
            } else {
                Sealing::NotOwned
            });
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

    /// The bucket shard `shard` of `index` (uuid `index_uuid`) is a member
    /// of, whoever holds it; none for a shard with its own head.
    ///
    /// # Errors
    ///
    /// The store failing, or a descriptor that does not parse.
    pub fn bucket_of(
        &self,
        (index, shard): (&str, u32),
        index_uuid: &str,
    ) -> Result<Option<String>, ClusterError> {
        Ok(self
            .member_of(index, shard, Some(index_uuid))?
            // ALLOC: one bucket id a lift.
            .map(|member| member.bucket_id().to_owned()))
    }

    /// Whether the head of shard `shard` of `index` (its bucket's, for a
    /// member) still names this process (`owner`) at `term` for incarnation
    /// `index_uuid`: one GET. A member's seal asks it after the manifest
    /// swap, so a take that read the manifest before the seal is seen.
    ///
    /// # Errors
    ///
    /// The store failing, or a head that does not parse.
    pub fn holds(
        &self,
        (index, shard): (&str, u32),
        owner: (&str, &str),
        term: i64,
        index_uuid: &str,
    ) -> Result<bool, ClusterError> {
        Ok(self.read(index, shard)?.is_some_and(|head| {
            head.term == term
                && head.owned_by(owner.0, owner.1)
                && head.index_uuid.as_deref() == Some(index_uuid)
        }))
    }
}
