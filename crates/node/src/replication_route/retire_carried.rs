//! The source's retire of an alias or data stream a slot move carried
//! (`docs/specs/serverless-clusters` AC-44): once the move flipped, the
//! record here names only copies the move sealed, and the target holds the
//! carried one, so the retire deletes it with them.
//!
//! The record is deleted, conditional on the generation read, only when
//! every member (and every member a pending change adds) is an index sealed
//! by this move, a tombstone or absent; a reservation never published is
//! deleted once its deadline passed. Anything else is counted left. No
//! change check is asked: the slot is another cluster's now, and the check
//! refuses every change in it.
//!
//! Cost: one GET of the record, one GET a member, and the conditional
//! delete; a record left costs its reads only.

use oss_meta::Target;

use super::ReplicationService;
use super::retire_pass::Fate;

/// The most of a record or a member's record read: larger ones are left.
const RECORD_BYTES: usize = 64 << 10;

impl ReplicationService {
    /// Retires the alias or data stream `name` if move `id` took all of it.
    pub(super) fn retire_carried(&self, name: &str, id: &str) -> Result<Fate, String> {
        // ALLOC: one record buffer, within the reservation sized for the
        // retire's buffers, which are given back by now.
        let mut buf = vec![0u8; RECORD_BYTES];
        let read = match self.descriptors.resolve_raw(name, &mut buf) {
            Ok(read) => read,
            // A record past the buffer is there: left.
            Err(e) if e.is_short_buffer() => return Ok(Fate::Left),
            Err(e) => return Err(e.to_string()),
        };
        let record = match read.target {
            Target::Absent => return Ok(Fate::Gone),
            Target::Index(_) => return Ok(Fate::Left),
            Target::Alias(record) => record,
        };
        let now = crate::clock::now_millis();
        let now = i64::try_from(now).unwrap_or(i64::MAX);
        let due = if record.creation_pending() {
            // Never published: a reservation left once its deadline passed.
            record.mutation_until() < now
        } else {
            let members = record.indices.iter().chain(record.pending_additions());
            let mut moved = true;
            for member in members {
                if !self.moved_by(member.as_ref(), id)? {
                    moved = false;
                    break;
                }
            }
            moved
        };
        if !due {
            return Ok(Fate::Left);
        }
        match self
            .descriptors
            .delete_moved_alias(name, read.generation, now)
        {
            Ok(true) => Ok(Fate::Retired),
            // Changed since read: judged again at the next visit.
            Ok(false) => Ok(Fate::Left),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Whether `member` is an index sealed by move `id`, a tombstone or
    /// absent.
    fn moved_by(&self, member: &str, id: &str) -> Result<bool, String> {
        // ALLOC: one record buffer, given back before the next member.
        let mut buf = vec![0u8; RECORD_BYTES];
        match self.descriptors.resolve_raw(member, &mut buf) {
            Ok(read) => Ok(match read.target {
                Target::Absent => true,
                Target::Index(record) => record.sealed_by_move().as_deref() == Some(id),
                Target::Alias(_) => false,
            }),
            Err(e) if e.is_short_buffer() => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }
}
