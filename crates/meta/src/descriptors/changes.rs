//! The check every update and delete of a name asks, and the seal that
//! refuses them: a slot move freezes the names it moves in the map, then
//! seals each index in its own record, so a node whose map is behind is
//! refused by the record it would replace.

use std::sync::Arc;

use oss_blob::SwapOutcome;
use oss_format::{ChangeKind, IndexRecord};

use super::{DescriptorStore, prefix, wiring::CreateCheck};
use crate::MetaError;

/// The error type a change of a sealed index answers, as a doc write does.
pub const SLOT_SEALED: &str = "serverless_slot_sealed";

/// How every refusal a slot move makes of a change ends its reason: a
/// caller that retries on its own, such as an ISM step, waits for the move
/// rather than counting a failure.
pub const UNTIL_MOVED: &str = "retry once it moved";

/// The refusal of a retire of `name`, whose record holds no slot seal.
pub(crate) fn not_sealed(name: &str) -> MetaError {
    MetaError::Refused {
        status: 409,
        kind: "serverless_slot_unsealed_exception",
        // ALLOC: error path; one message.
        reason: format!("[{name}] is not sealed for a move, so it is not retired"),
    }
}

/// The type of an automatic retire's refusal of an index sealed, but not
/// by the move retiring: its seal names another move, or none.
pub const SEALED_BY_OTHER: &str = "serverless_slot_sealed_by_other_exception";

/// The refusal of an automatic retire of an index whose seal names another
/// move, or none.
pub(crate) fn sealed_by_another(name: &str) -> MetaError {
    MetaError::Refused {
        status: 409,
        kind: SEALED_BY_OTHER,
        // ALLOC: error path; one message.
        reason: format!("[{name}] is not sealed by this move, so this move does not retire it"),
    }
}

/// What a change knows of the descriptor it replaces: the generation it
/// read and whether that record holds the slot seal.
#[derive(Clone, Copy, Debug)]
pub struct HeldAt {
    /// The generation the record was read at.
    pub generation: u64,
    /// Whether the record read holds the slot seal.
    pub sealed: bool,
}

impl HeldAt {
    /// A record read at `generation` that holds no seal: one this caller
    /// wrote itself, such as a create it just made.
    #[must_use]
    pub fn unsealed(generation: u64) -> Self {
        Self {
            generation,
            sealed: false,
        }
    }

    /// `record`, read at `generation`.
    #[must_use]
    pub fn of(record: &IndexRecord<'_>, generation: u64) -> Self {
        Self {
            generation,
            sealed: record.slot_sealed(),
        }
    }
}

impl DescriptorStore {
    /// Asks `check` before every update and delete of a name (an index's
    /// descriptor, an alias's record): a rule such as which names a moving
    /// slot keeps unchanged. Unset, nothing is asked.
    #[must_use]
    pub fn check_changes_with(mut self, check: Arc<dyn CreateCheck>) -> Self {
        self.change_check = Some(check);
        self
    }

    /// The change check's answer for `name`, with no request: for a caller
    /// about to change `name` some other way first, such as a delete filing
    /// its reclaim intent.
    ///
    /// # Errors
    ///
    /// The check's refusal.
    pub fn check_change(&self, name: &str) -> Result<(), MetaError> {
        match &self.change_check {
            Some(check) => check.check(name),
            None => Ok(()),
        }
    }

    /// [`Self::check_held`] for a delete: the change check's delete rule.
    ///
    /// # Errors
    ///
    /// The check's refusal, or 503 [`SLOT_SEALED`].
    pub fn check_delete_held(&self, name: &str, held: HeldAt) -> Result<(), MetaError> {
        if held.sealed {
            return self.check_held(name, held);
        }
        match &self.change_check {
            Some(check) => check.check_delete(name),
            None => Ok(()),
        }
    }

    /// [`Self::delete_if_unchanged`] for a record `held` read sealed for a
    /// move that ended elsewhere: the source's retire of its copy, the one
    /// delete a seal and the change check let pass. The caller decides the
    /// move ended; a record that is not sealed is refused 409.
    ///
    /// # Errors
    ///
    /// As for [`Self::delete_if_unchanged`], and 409 when not sealed.
    pub fn delete_sealed_if_unchanged(
        &self,
        name: &str,
        held: HeldAt,
        now_millis: i64,
    ) -> Result<bool, MetaError> {
        if !held.sealed {
            return Err(not_sealed(name));
        }
        self.delete_held(name, held, now_millis)
    }

    /// Deletes `name`'s alias or data stream register if it still stands
    /// at `generation`, asking no change check: the source's retire of a
    /// record a slot move carried to another cluster, whose slot the check
    /// refuses every change in. The caller decides the move ended and the
    /// record's members went with it.
    ///
    /// # Errors
    ///
    /// As for [`Self::delete_if_unchanged`] past its checks.
    pub fn delete_moved_alias(
        &self,
        name: &str,
        generation: u64,
        now_millis: i64,
    ) -> Result<bool, MetaError> {
        let held = HeldAt {
            generation,
            sealed: false,
        };
        self.delete_held(name, held, now_millis)
    }

    /// Whether a change may meet a sealed record: the change check says
    /// slots can move.
    #[must_use]
    pub fn moves(&self) -> bool {
        self.change_check
            .as_ref()
            .is_some_and(|check| check.moves())
    }

    /// [`Self::check_change`] for `record`, the one a change would
    /// replace, and a refusal when it holds the slot seal. Users cannot set
    /// or clear the key; only [`Self::update_slot_seal`] does.
    ///
    /// # Errors
    ///
    /// The check's refusal, or 503 [`SLOT_SEALED`].
    pub fn check_record_change(&self, record: &IndexRecord<'_>) -> Result<(), MetaError> {
        self.check_held(&record.name, HeldAt::of(record, 0))
    }

    /// [`Self::check_change`] for `name`, and a refusal when the record
    /// `held` read holds the slot seal: what every update and delete asks
    /// before its request.
    ///
    /// # Errors
    ///
    /// The check's refusal, or 503 [`SLOT_SEALED`].
    pub fn check_held(&self, name: &str, held: HeldAt) -> Result<(), MetaError> {
        if held.sealed {
            return Err(MetaError::Refused {
                status: 503,
                kind: SLOT_SEALED,
                // ALLOC: error path; one message.
                reason: format!("[{name}] is sealed for a move to another cluster; {UNTIL_MOVED}"),
            });
        }
        self.check_change(name)
    }

    /// Replaces the descriptor of `record`'s name, which sets or clears the
    /// slot seal, if its register still holds `expected`; the new
    /// generation, or `None` when it moved. Asks no check: the seal and its
    /// lift are the move's own changes.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] when the record does not fit `buf`.
    pub fn update_slot_seal(
        &self,
        record: &IndexRecord<'_>,
        expected: u64,
        buf: &mut [u8],
    ) -> Result<Option<u64>, MetaError> {
        self.update_unchecked(record, expected, buf)
    }

    /// Replaces the descriptor `held` read with `record`, if its register
    /// still holds that generation; the new generation, or `None` when it
    /// moved. Refused first when the held record is sealed or the change
    /// check refuses the name: the held record, not `record`, so a change
    /// that drops the seal's key is refused as well.
    ///
    /// # Errors
    ///
    /// The refusal; [`MetaError::Format`] when the record does not fit
    /// `buf`.
    pub fn update(
        &self,
        held: HeldAt,
        record: &IndexRecord<'_>,
        buf: &mut [u8],
    ) -> Result<Option<u64>, MetaError> {
        self.check_held(&record.name, held)?;
        self.update_unchecked(record, held.generation, buf)
    }

    pub(super) fn update_unchecked(
        &self,
        record: &IndexRecord<'_>,
        expected: u64,
        buf: &mut [u8],
    ) -> Result<Option<u64>, MetaError> {
        let key = self.existing_key(&record.name)?;
        let len = record.write(buf)?;
        Ok(match self.state.swap(&key, expected, prefix(buf, len))? {
            SwapOutcome::Applied(generation) => {
                self.applied(&record.name);
                self.changed(&record.name, ChangeKind::Changed);
                Some(generation)
            }
            SwapOutcome::Conflict(_) => None,
        })
    }
}
