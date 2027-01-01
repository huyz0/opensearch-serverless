//! The source's retire of an alias or data stream a slot move carried
//! (`docs/specs/serverless-clusters` AC-44): once the move flipped, the
//! record here names only copies the move sealed, and the target holds the
//! carried one, so the retire deletes it with them.
//!
//! The record is deleted, conditional on the generation read, only when
//! every member (and every member a pending change adds) is an index sealed
//! by this move, a tombstone or absent; a record whose members are all gone
//! is deleted too, though no move carried it. A reservation never
//! published is deleted once its deadline passed, without undoing the
//! hints it wrote (readers confirm a hint, so one left costs a GET at its
//! index's next detach). Anything else is counted left. The delete asks the
//! change check as any delete does: after the flip it refuses nothing in
//! the span. A record changed since read, or a delete refused 503 (a map
//! not read yet), fails the pass, which resumes from its checkpoint and
//! judges the record again, so none is stranded by the move ending.
//!
//! Cost: one GET of the record (beside the index retire's own read, which
//! found no index), one GET a member, and the delete (the
//! conditional delete; in tombstone mode a marker PUT and the swap); a
//! record left costs its reads only.

use oss_meta::{HeldAt, MetaError, Target};

use super::ReplicationService;
use super::retire_pass::Fate;

/// The most of a record or a member's record read: larger ones are left.
const RECORD_BYTES: usize = 64 << 10;

impl ReplicationService {
    /// Retires the alias or data stream `name` if move `id` took all of it.
    pub(super) fn retire_carried(&self, name: &str, id: &str) -> Result<Fate, String> {
        // Two buffers, the record's and one reused for each member, each
        // half of the retire's delete reservation, held through the pass and
        // unused by any delete meanwhile.
        let bytes = (self.deletes.remove_bytes() / 2).min(RECORD_BYTES);
        // ALLOC: one record buffer, within the pass's reservation.
        let mut buf = vec![0u8; bytes];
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
            // ALLOC: one member buffer, within the pass's reservation.
            let mut member_buf = vec![0u8; bytes];
            let mut moved = true;
            for member in members {
                if !self.moved_by(member.as_ref(), id, &mut member_buf)? {
                    moved = false;
                    break;
                }
            }
            moved
        };
        if !due {
            return Ok(Fate::Left);
        }
        let held = HeldAt::unsealed(read.generation);
        match self.descriptors.delete_if_unchanged(name, held, now) {
            Ok(true) => Ok(Fate::Retired),
            // ALLOC: error path; one message.
            Ok(false) => Err(format!("[{name}] changed while retired; judged again")),
            Err(MetaError::Refused { status: 409, .. }) => Ok(Fate::Left),
            Err(e) => Err(e.to_string()),
        }
    }

    /// Whether `member` is an index sealed by move `id`, a tombstone or
    /// absent.
    fn moved_by(&self, member: &str, id: &str, buf: &mut [u8]) -> Result<bool, String> {
        match self.descriptors.resolve_raw(member, buf) {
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
