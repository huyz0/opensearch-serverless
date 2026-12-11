//! The step a drain and a repair walk share (docs/specs/ebs-repair-walk,
//! W2): look at a shard's commit, have holders keep it, look again.

use std::sync::Arc;
use std::time::Duration;

use oss_blob::register::ABSENT_GENERATION;
use oss_cluster::copies::WriterCopy;
use oss_transport::actions::copy_confirm::CopyFile;
use oss_writer::publish::GateVerdict;

use super::{Commits, Look, MOVES, Waiting};
use crate::copy_gate::ShardGate;

/// A set holders must keep: its (term, generation) and extents.
pub type Kept = ((u64, u64), Arc<[CopyFile]>);

/// What holders must keep for the commit a look found: its key and
/// extents in, each set to keep out, the published one first.
pub type ToKeep<'a> = &'a dyn Fn((u64, u64), &Arc<[CopyFile]>) -> Vec<Kept>;

/// How a shard's step ended when it did not wait.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// The index is gone, is another index, or lacks the shard; or the
    /// shard has published nothing and no set kept may publish.
    Gone,
    /// Holders keep the commit the register names, and the register did
    /// not move while they were asked.
    Settled,
}

/// The shard a step works on, and how it asks.
pub struct Shard<'a> {
    /// The index's name.
    pub index: &'a str,
    /// The index's uuid.
    pub uuid: &'a str,
    /// The shard's number.
    pub number: u32,
    /// The shard's gate.
    pub gate: &'a ShardGate,
    /// The copy besides holders that counts.
    pub writer: WriterCopy<'a>,
    /// The longest one commit's asks may take.
    pub budget: Duration,
    /// Whether this node holds the shard's sets (a drain's), so holders
    /// asked of a commit on node disks copy from it first.
    pub holds: bool,
}

/// Looks at `shard`, has holders keep each set `to_keep` names for the
/// commit found (the published one first), and looks again: settled when
/// every set was kept and the register did not move. A register that moves
/// is followed up to [`MOVES`] times; `stopped` ends the asks early.
///
/// # Errors
///
/// Why the shard waits: the look's reason, too few holders (`Fleet`), a
/// holder keeping a newer generation than the register names (`Stale`),
/// a register that kept moving (`Moving`), or a stop (`Error`).
pub fn keep_up(
    commits: &dyn Commits,
    shard: &Shard<'_>,
    to_keep: ToKeep<'_>,
    stopped: &dyn Fn() -> bool,
) -> Result<Step, Waiting> {
    let mut look = commits.look(shard.index, shard.uuid, shard.number);
    for _ in 0..MOVES {
        let (term, generation, files, on_disks) = match look {
            Look::Gone => return Ok(Step::Gone),
            Look::Wait(reason) => return Err(reason),
            Look::Commit {
                term,
                generation,
                files,
                on_disks,
            } => (term, generation, files, on_disks),
        };
        let mut stale = false;
        let mut asked = false;
        for (key, files) in to_keep((term, generation), &files) {
            if stopped() {
                return Err(Waiting::Error);
            }
            // The absent register's own list is empty: nothing to keep.
            if generation == ABSENT_GENERATION && files.is_empty() {
                continue;
            }
            asked = true;
            let verdict = match &on_disks {
                // No writer's copy counts, and holders copy from the nodes
                // the commit names (docs/specs/ebs-accept EA-v).
                Some(named) => {
                    shard
                        .gate
                        .keep_on_disks((key, &files), shard.budget, (named, shard.holds))
                }
                None => shard.gate.keep(shard.writer, key, &files, shard.budget),
            };
            match verdict {
                GateVerdict::Enough => {}
                GateVerdict::Stale => {
                    stale = true;
                    break;
                }
                GateVerdict::Short => return Err(Waiting::Fleet),
            }
        }
        if !asked && generation == ABSENT_GENERATION {
            // Nothing published and nothing kept that may publish: no ask
            // to hold, so no second look.
            return Ok(Step::Gone);
        }
        let again = commits.look(shard.index, shard.uuid, shard.number);
        let moved = !matches!(
            &again,
            Look::Commit { term: t, generation: g, .. } if (*t, *g) == (term, generation)
        );
        if !moved {
            return if stale {
                Err(Waiting::Stale)
            } else {
                Ok(Step::Settled)
            };
        }
        look = again;
    }
    Err(Waiting::Moving)
}
