//! One shard copy's routing (`ShardRouting`), its allocation id, and why
//! it is unassigned (`UnassignedInfo`).
//!
//! Ported from `server/src/main/java/org/opensearch/cluster/routing/ShardRouting.java`
//! (`writeToThin`), `AllocationId.java` and `UnassignedInfo.java` at 3.10.0.

use oss_transport::exception::RemoteException;
use oss_transport::stream::{Input, Output};

use crate::error::StateError;
use crate::map::Set;
use crate::routing::recovery::RecoverySource;
use crate::wire::{
    read_list, read_optional_string_list, write_optional_string_list, write_strings,
};

const WHAT: &str = "a shard routing";

/// `ShardRoutingState` values.
pub mod state {
    /// Not on any node.
    pub const UNASSIGNED: u8 = 1;
    /// Recovering on its node.
    pub const INITIALIZING: u8 = 2;
    /// Serving.
    pub const STARTED: u8 = 3;
    /// Moving to another node.
    pub const RELOCATING: u8 = 4;
    /// Being split in place.
    pub const SPLITTING: u8 = 5;
}

/// `AllocationId`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AllocationId {
    /// The id.
    pub id: String,
    /// The relocation's id, while relocating.
    pub relocation_id: Option<String>,
    /// The children's allocation ids, while splitting.
    pub split_child_ids: Option<Vec<String>>,
    /// The parent's allocation id, for a child of a split.
    pub parent_id: Option<String>,
}

impl AllocationId {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        Ok(Self {
            id: input.string(WHAT)?,
            relocation_id: input.optional_string(WHAT)?,
            split_child_ids: read_optional_string_list(input, WHAT)?,
            parent_id: input.optional_string(WHAT)?,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.string(&self.id)?;
        out.optional_string(self.relocation_id.as_deref())?;
        write_optional_string_list(out, self.split_child_ids.as_deref())?;
        Ok(out.optional_string(self.parent_id.as_deref())?)
    }
}

/// A failure as `writeException` wrote it, kept as its bytes: it writes
/// back as read, and [`Self::summary`] holds what could be decoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawException {
    /// The bytes, from the presence flag on.
    pub bytes: Vec<u8>,
    /// The exception read from them.
    pub summary: RemoteException,
}

/// The number of `UnassignedInfo.Reason` values at 3.10.0.
const REASONS: u8 = 17;
/// The number of `AllocationStatus` values.
const STATUSES: u8 = 6;

/// `UnassignedInfo`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnassignedInfo {
    /// `Reason` ordinal (`INDEX_CREATED` 0 ... `CHILD_SHARD_CREATED` 16).
    pub reason: u8,
    /// When it became unassigned, epoch millis.
    pub unassigned_time_millis: i64,
    /// Whether its allocation is delayed.
    pub delayed: bool,
    /// A message.
    pub message: Option<String>,
    /// The failure that unassigned it.
    pub failure: Option<RawException>,
    /// How many allocations failed.
    pub failed_allocations: i32,
    /// `AllocationStatus` id.
    pub last_allocation_status: u8,
    /// Nodes it failed on.
    pub failed_node_ids: Set<String>,
}

impl UnassignedInfo {
    fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let reason = input.byte(WHAT)?;
        if reason >= REASONS {
            return Err(StateError::malformed(
                WHAT,
                "an unassigned reason past the last",
            ));
        }
        let unassigned_time_millis = input.long(WHAT)?;
        let delayed = input.bool(WHAT)?;
        let message = input.optional_string(WHAT)?;
        let failure = read_failure(input)?;
        let failed_allocations = input.vint(WHAT)?;
        let last_allocation_status = input.byte(WHAT)?;
        if last_allocation_status >= STATUSES {
            return Err(StateError::malformed(
                WHAT,
                "an allocation status past the last",
            ));
        }
        let failed_node_ids = Set::from_vec(read_list(input, 1, WHAT, |i| Ok(i.string(WHAT)?))?);
        Ok(Self {
            reason,
            unassigned_time_millis,
            delayed,
            message,
            failure,
            failed_allocations,
            last_allocation_status,
            failed_node_ids,
        })
    }

    fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.byte(self.reason)?;
        out.long(self.unassigned_time_millis)?;
        out.bool(self.delayed)?;
        out.optional_string(self.message.as_deref())?;
        match &self.failure {
            None => out.bool(false)?,
            Some(raw) => out.bytes(&raw.bytes)?,
        }
        out.vint(self.failed_allocations)?;
        out.byte(self.last_allocation_status)?;
        write_strings(out, self.failed_node_ids.as_slice())
    }
}

/// `readException`, keeping the bytes. One whose fields the transport's
/// reader does not know cannot be measured, so it is refused.
fn read_failure(input: &mut Input<'_>) -> Result<Option<RawException>, StateError> {
    let rest = input.rest();
    let start = input.position();
    let Some(summary) = RemoteException::read(input)? else {
        return Ok(None);
    };
    if !summary.complete {
        return Err(StateError::unsupported(
            "an unassigned shard's failure",
            format!("{:?}", summary.kind),
        ));
    }
    let len = input.position().saturating_sub(start);
    let bytes = rest
        .get(..len)
        .ok_or_else(|| StateError::malformed(WHAT, "a failure past the input"))?;
    // ALLOC: the failure's own bytes, at most the input.
    Ok(Some(RawException {
        bytes: bytes.to_vec(),
        summary,
    }))
}

/// One shard copy, without its index and shard number (`writeToThin`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShardRouting {
    /// The node holding it.
    pub current_node_id: Option<String>,
    /// The node it moves to, while relocating.
    pub relocating_node_id: Option<String>,
    /// Whether it is the primary.
    pub primary: bool,
    /// Whether it serves searches only.
    pub search_only: bool,
    /// Its `ShardRoutingState` (see [`state`]).
    pub state: u8,
    /// Where it recovers from, when unassigned or initializing.
    pub recovery_source: Option<RecoverySource>,
    /// Why it is unassigned.
    pub unassigned_info: Option<UnassignedInfo>,
    /// Its allocation id.
    pub allocation_id: Option<AllocationId>,
    /// Its expected size, when relocating, initializing or splitting.
    pub expected_shard_size: Option<i64>,
}

fn has_recovery_source(state: u8) -> bool {
    state == state::UNASSIGNED || state == state::INITIALIZING
}

fn has_size(state: u8) -> bool {
    matches!(
        state,
        state::RELOCATING | state::INITIALIZING | state::SPLITTING
    )
}

impl ShardRouting {
    /// `new ShardRouting(shardId, StreamInput)`.
    ///
    /// # Errors
    ///
    /// As the stream reads; malformed for a state outside 1 to 5.
    pub fn read(input: &mut Input<'_>) -> Result<Self, StateError> {
        let current_node_id = input.optional_string(WHAT)?;
        let relocating_node_id = input.optional_string(WHAT)?;
        let primary = input.bool(WHAT)?;
        let search_only = input.bool(WHAT)?;
        let state = input.byte(WHAT)?;
        if !(state::UNASSIGNED..=state::SPLITTING).contains(&state) {
            return Err(StateError::malformed(
                WHAT,
                "a routing state outside 1 to 5",
            ));
        }
        let recovery_source = if has_recovery_source(state) {
            Some(RecoverySource::read(input)?)
        } else {
            None
        };
        let unassigned_info = if input.bool(WHAT)? {
            Some(UnassignedInfo::read(input)?)
        } else {
            None
        };
        let allocation_id = if input.bool(WHAT)? {
            Some(AllocationId::read(input)?)
        } else {
            None
        };
        let expected_shard_size = if has_size(state) {
            Some(input.long(WHAT)?)
        } else {
            None
        };
        Ok(Self {
            current_node_id,
            relocating_node_id,
            primary,
            search_only,
            state,
            recovery_source,
            unassigned_info,
            allocation_id,
            expected_shard_size,
        })
    }

    /// `writeToThin`.
    ///
    /// # Errors
    ///
    /// As the stream writes; malformed when the recovery source or size is
    /// present or absent against what the state requires.
    pub fn write(&self, out: &mut Output<'_>) -> Result<(), StateError> {
        out.optional_string(self.current_node_id.as_deref())?;
        out.optional_string(self.relocating_node_id.as_deref())?;
        out.bool(self.primary)?;
        out.bool(self.search_only)?;
        out.byte(self.state)?;
        match (&self.recovery_source, has_recovery_source(self.state)) {
            (Some(source), true) => source.write(out)?,
            (None, false) => {}
            _ => {
                return Err(StateError::malformed(
                    WHAT,
                    "a recovery source against its state",
                ));
            }
        }
        match &self.unassigned_info {
            None => out.bool(false)?,
            Some(info) => {
                out.bool(true)?;
                info.write(out)?;
            }
        }
        match &self.allocation_id {
            None => out.bool(false)?,
            Some(id) => {
                out.bool(true)?;
                id.write(out)?;
            }
        }
        match (self.expected_shard_size, has_size(self.state)) {
            (Some(size), true) => out.long(size)?,
            (None, false) => {}
            _ => {
                return Err(StateError::malformed(
                    WHAT,
                    "an expected size against its state",
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "shard_tests.rs"]
mod tests;
