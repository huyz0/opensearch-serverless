//! What a role asks of whatever opens its shards, and what an open or a
//! hand-over came to.

use std::sync::Arc;

use oss_cluster::heads::{Sealing, TransferRead};
use oss_format::{ShardHead, ShardRef};
use oss_mem::MemoryBudget;
use oss_writer::bulk::IndexInfo;

use super::super::WriterRole;
use super::super::prepare::standby::Standby;

/// Why a shard cannot be opened here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenRefused {
    /// Why, as a message.
    pub reason: String,
    /// The live node whose head holds the shard, when that is why.
    pub holder: Option<String>,
}

impl std::fmt::Display for OpenRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.reason)
    }
}

impl From<String> for OpenRefused {
    fn from(reason: String) -> Self {
        Self {
            reason,
            holder: None,
        }
    }
}

/// What a head hand-over came to.
#[derive(Debug)]
pub enum HandOver {
    /// The head was written naming the new owner: as written.
    Done(ShardHead),
    /// The swap may have landed before its answer was lost.
    Unknown,
    /// The head changed since it was read: it was not handed over.
    Cannot,
}

/// A bucket member's entry in its bucket's manifest, by bucket and index
/// uuid.
pub trait MemberEntries: Send + Sync {
    /// The member's latest commit and its version (`None` before its
    /// first), and whether it is sealed for a move.
    ///
    /// # Errors
    ///
    /// The bucket manifest could not be read, as text.
    fn read(&self, bucket: &str, uuid: &str) -> Result<MemberRead, String>;

    /// Seals the member for a move, or lifts its seal: one manifest swap
    /// unless it says so already.
    ///
    /// # Errors
    ///
    /// The bucket manifest could not be read or swapped, as text.
    fn seal(&self, bucket: &str, uuid: &str, sealed: bool) -> Result<(), String>;
}

/// A bucket member's latest commit and version, and its seal.
pub type MemberRead = (Option<(Vec<u8>, u64)>, bool);

/// Where an opener reads and seals bucket members' entries.
pub type MemberCommitRead = Arc<dyn MemberEntries>;

/// What a role asks when a write names a shard it does not hold.
pub trait ShardOpener: Send + Sync {
    /// Opens `shard` of `index` on `role`.
    ///
    /// # Errors
    ///
    /// Why the shard cannot be held here, with the holder when another live
    /// node holds it.
    fn open(&self, role: &WriterRole, index: &IndexInfo, shard: u32) -> Result<(), OpenRefused>;

    /// Sets the seal of the head of shard `at` (`(index, uuid, shard)`),
    /// which this process holds at `term`, to `sealed`, for a move to
    /// another serverless cluster. An opener with no heads seals nothing.
    ///
    /// # Errors
    ///
    /// The head store failing.
    fn seal(&self, _at: (&str, &str, u32), _term: i64, _sealed: bool) -> Result<Sealing, String> {
        Err("this node's opener keeps no shard heads".to_owned())
    }

    /// Clears the seal of shard `at` (index, uuid, shard) when it is a
    /// bucket's member sealed in its entry, with no head held: a lift for a
    /// member no process can open, because its log holds writes the seal
    /// keeps out. Whether the entry was sealed; an opener with no buckets
    /// answers false.
    ///
    /// # Errors
    ///
    /// The head store or the bucket manifest failing.
    fn lift_entry(&self, _at: (&str, &str, u32)) -> Result<bool, String> {
        Ok(false)
    }

    /// Gives back the head of a shard this node closed at `term`, when it
    /// still names this process; whether it did. An opener with no head to
    /// give back answers false.
    fn give_back(&self, _index: &str, _uuid: &str, _shard: u32, _term: i64) -> bool {
        false
    }

    /// Reads the head of a shard this node holds at `term`, to be handed
    /// to node `to_node` by [`Self::hand_over`]: `None` when it cannot be
    /// handed over (an opener with no heads, a bucket member, a head that
    /// no longer names this process, a read that failed).
    fn hand_over_read(
        &self,
        _at: (&str, &str, u32),
        _term: i64,
        _to_node: &str,
    ) -> Option<TransferRead> {
        None
    }

    /// Hands the head `read` to process `to` (node and ephemeral id) in one
    /// swap.
    fn hand_over(&self, _read: TransferRead, _to: (&str, &str)) -> HandOver {
        HandOver::Cannot
    }

    /// Opens `shard` of `index` only when its head was handed to this
    /// process: whether it did. It never takes a head that was not.
    ///
    /// # Errors
    ///
    /// As [`Self::open`], for a handed-over shard that cannot be opened.
    fn open_handed(&self, _: &WriterRole, _: &IndexInfo, _: u32) -> Result<bool, OpenRefused> {
        Ok(false)
    }

    /// As [`Self::open_handed`], with the head given rather than read (the
    /// head the old holder wrote) and the commit register at `generation`
    /// when the old holder knew it.
    ///
    /// # Errors
    ///
    /// As [`Self::open`], for a handed-over shard that cannot be opened.
    fn open_handed_as(
        &self,
        _: &WriterRole,
        _: &IndexInfo,
        _: u32,
        _head: ShardHead,
        _generation: Option<u64>,
    ) -> Result<bool, OpenRefused> {
        Ok(false)
    }

    /// The ephemeral id of the process this opener takes heads as; `None`
    /// for an opener that takes no heads.
    fn ephemeral_id(&self) -> Option<&str> {
        None
    }

    /// Restores the commit shard `at`'s register names into a standby, its
    /// bytes reserved from `budget` and at most the bound given with it. An
    /// opener that reads no store keeps none.
    ///
    /// # Errors
    ///
    /// No memory for the standby.
    fn standby(
        &self,
        _at: &ShardRef<'_>,
        _budget: (&MemoryBudget, u64),
    ) -> Result<Option<Standby>, String> {
        Ok(None)
    }

    /// [`Self::standby`] for a shard on node disks: the commit is kept from
    /// the nodes holding it, `from` (the shard's holder) first, into this
    /// node's local copies of `role`, and restored from them alone, never
    /// read from the object store. An opener that keeps no local copies
    /// keeps none.
    ///
    /// # Errors
    ///
    /// No memory for the standby.
    fn standby_on_disks(
        &self,
        _role: &WriterRole,
        _at: &ShardRef<'_>,
        _budget: (&MemoryBudget, u64),
        _from: Option<&str>,
    ) -> Result<Option<Standby>, String> {
        Ok(None)
    }
}

#[cfg(test)]
#[path = "contract_tests.rs"]
mod tests;
