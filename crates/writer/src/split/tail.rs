//! A split's tail: the records of the unit being split that landed after
//! the commit its halves were built from, read from this node's own log
//! (the runs a pin kept, [`crate::log::NodeLogCommitter::held_runs`]) and
//! handed to the half each record routes to, as the Java's split mover
//! replays the unit's log into its halves.
//!
//! Records are handed over in log order, one at a time, as each blob is
//! read: nothing is buffered whole. A read can start after a position an
//! earlier read ended at, so the mover reads most of the tail while writes
//! go on and only the rest under its hold.

use std::collections::BTreeMap;
use std::fmt;

use oss_cluster::routing::{Split, routing_hash};
use oss_format::{OrdinalRange, ShardKey, WalRecord, trim_below};

use crate::log::{NodeLogTakeover, Position, TakeoverError};

/// The half of a split a record routes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    /// The half covering the lower hashes.
    Left,
    /// The half covering the upper hashes.
    Right,
}

/// Why a tail read stopped.
#[derive(Debug)]
pub enum TailError {
    /// The log could not be read.
    Log(TakeoverError),
    /// A record routes to neither half: it is not the split unit's.
    Outside(String),
    /// The consumer refused a record, with its reason.
    Refused(String),
}

impl fmt::Display for TailError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Log(e) => write!(f, "reading the split's tail: {e}"),
            Self::Outside(id) => write!(f, "the tail's record [{id}] routes to neither half"),
            Self::Refused(why) => write!(f, "a half refused a tail record: {why}"),
        }
    }
}

impl std::error::Error for TailError {}

impl From<TakeoverError> for TailError {
    fn from(e: TakeoverError) -> Self {
        Self::Log(e)
    }
}

/// Hands each of `shard`'s records in `held` (epoch to runs, from
/// `held_runs`) that landed after `after` and whose sequence number is
/// above `through` (the commit's checkpoint) to `each`, in log order,
/// deletions included. Returns the last slot of `held` past `after`, or
/// `after` when there is none: where the next read starts.
///
/// `own` is a reader of this node's log made for this read: it keeps the
/// headers it reads, at most the pin's blob bound of them, until dropped.
///
/// One GET for each blob's header, and one for its slice (or its body,
/// when it holds other shards' records too) when the slice holds records
/// above `through`; no LIST.
///
/// # Errors
///
/// A log read failing, or `each` refusing a record; the read stops there.
pub fn read_shard_tail(
    own: &NodeLogTakeover,
    held: &BTreeMap<u64, Vec<OrdinalRange>>,
    shard: &ShardKey,
    after: Option<Position>,
    through: i64,
    mut each: impl FnMut(WalRecord<'_>) -> Result<(), TailError>,
) -> Result<Option<Position>, TailError> {
    let mut end = after;
    for (&epoch, runs) in held.range(after.map_or(0, |a| a.epoch)..) {
        let runs = match after.filter(|a| a.epoch == epoch) {
            Some(a) => trim_below(runs, a.ordinal.saturating_add(1)),
            // ALLOC: one epoch's runs, a handful.
            None => runs.clone(),
        };
        let Some(last) = runs.iter().map(|r| r.to).max() else {
            continue;
        };
        own.for_each_record_in_above(epoch, &runs, shard, through, |record| {
            if record.has_sequence_identity() && record.seq_no() <= through {
                return Ok(());
            }
            each(record)
        })?;
        end = Some(Position {
            epoch,
            ordinal: last,
        });
    }
    Ok(end)
}

/// Hands each of `shard`'s records in `held` (epoch to runs, from
/// `held_runs`) that landed after `after` and whose sequence number is
/// above `through` (the build commit's checkpoint) to `each`, with the half
/// of `split` its routing (else its id) names, in log order, as
/// [`read_shard_tail`] reads them.
///
/// # Errors
///
/// A log read failing, a record routing to neither half, or `each`
/// refusing one; the read stops there.
pub fn read_tail(
    own: &NodeLogTakeover,
    held: &BTreeMap<u64, Vec<OrdinalRange>>,
    shard: &ShardKey,
    after: Option<Position>,
    through: i64,
    split: &Split,
    mut each: impl FnMut(Half, WalRecord<'_>) -> Result<(), String>,
) -> Result<Option<Position>, TailError> {
    read_shard_tail(own, held, shard, after, through, |record| {
        let hash = routing_hash(record.routing().unwrap_or(record.id()));
        let half = if split.left.covers(hash) {
            Half::Left
        } else if split.right.covers(hash) {
            Half::Right
        } else {
            // ALLOC: error path; one id.
            return Err(TailError::Outside(record.id().to_owned()));
        };
        each(half, record).map_err(TailError::Refused)
    })
}
