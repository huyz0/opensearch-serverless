//! `Translog.newSnapshot` and `Translog.readOperation`: reading the
//! generations back, newest first, or one operation at a known location.

use super::Translog;
use crate::translog::Location;
use crate::translog::error::TranslogError;
use crate::translog::operation::Operation;
use crate::translog::reader::GenerationReader;
use crate::translog::snapshot::Snapshot;

impl Translog {
    /// `Translog.newSnapshot(from, to, requiredFullRange)`: syncs, then reads
    /// every generation that may hold an operation in `from..=to`, newest
    /// first.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Refused`] for an empty or negative range; as
    /// [`Self::sync`].
    pub fn snapshot(
        &mut self,
        from_seq_no: i64,
        to_seq_no: i64,
        required_full_range: bool,
    ) -> Result<Snapshot, TranslogError> {
        if from_seq_no < 0 || from_seq_no > to_seq_no {
            return Err(TranslogError::Refused(format!(
                "not a range: [{from_seq_no}, {to_seq_no}]"
            )));
        }
        self.sync_inner()?;
        let current = self.current.synced_view();
        let generations = self
            .readers
            .iter()
            .chain(std::iter::once(&current))
            .rev()
            .filter(|r| {
                r.checkpoint.min_seq_no <= to_seq_no
                    && from_seq_no <= r.checkpoint.max_effective_seq_no()
            })
            .map(GenerationReader::snapshot)
            .collect();
        Ok(Snapshot::new(
            generations,
            from_seq_no,
            to_seq_no,
            required_full_range,
        ))
    }

    /// `Translog.newSnapshot()`: every operation.
    ///
    /// # Errors
    ///
    /// As [`Self::snapshot`].
    pub fn snapshot_all(&mut self) -> Result<Snapshot, TranslogError> {
        self.snapshot(0, i64::MAX, false)
    }

    /// `Translog.readOperation(Location)`: the operation at `location`; the
    /// open generation's buffer is written out first, unsynced, as Java's
    /// `TranslogWriter.read` does. `None` for a generation no longer held.
    ///
    /// # Errors
    ///
    /// As [`Self::sync`], or a damaged operation.
    pub fn read(&mut self, location: Location) -> Result<Option<Operation>, TranslogError> {
        if location.generation == self.current.generation() {
            self.tragic(|t| t.current.flush())?;
            return self.current.written_view().read_at(location).map(Some);
        }
        self.readers
            .iter()
            .find(|r| r.generation() == location.generation)
            .map(|r| r.read_at(location))
            .transpose()
    }
}
