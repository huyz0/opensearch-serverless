//! `TranslogDeletionPolicy` and `DefaultTranslogDeletionPolicy`: which
//! generations a trim may delete. A generation is kept while it holds an
//! operation above the safe commit's local checkpoint, or while the size or
//! file-count retention wants it.
//!
//! Not ported: retention by age (it reads file modification times, which
//! the disk seam does not offer) and retention locks (a [`super::Snapshot`]
//! holds its files open instead).

use super::error::TranslogError;

/// What a trim keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeletionPolicy {
    local_checkpoint_of_safe_commit: i64,
    /// `index.translog.retention.size` in bytes; negative turns it off.
    pub retention_size_in_bytes: i64,
    /// `index.translog.retention.total_files`.
    pub retention_total_files: i32,
}

impl Default for DeletionPolicy {
    /// Retention off, as an index with soft deletes has it: only the safe
    /// commit decides.
    fn default() -> Self {
        Self {
            local_checkpoint_of_safe_commit: crate::seqno::NO_OPS_PERFORMED,
            retention_size_in_bytes: -1,
            retention_total_files: 0,
        }
    }
}

/// A generation as the policy sees it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct GenerationInfo {
    pub(crate) generation: i64,
    pub(crate) size_in_bytes: u64,
}

impl DeletionPolicy {
    /// The safe commit's local checkpoint: every operation up to it is in
    /// Lucene.
    pub fn local_checkpoint_of_safe_commit(&self) -> i64 {
        self.local_checkpoint_of_safe_commit
    }

    /// `setLocalCheckpointOfSafeCommit`.
    ///
    /// # Errors
    ///
    /// [`TranslogError::Refused`] when it would go backwards.
    pub fn set_local_checkpoint_of_safe_commit(
        &mut self,
        checkpoint: i64,
    ) -> Result<(), TranslogError> {
        if checkpoint < self.local_checkpoint_of_safe_commit {
            return Err(TranslogError::Refused(format!(
                "local checkpoint of the safe commit can't go backwards: current [{}] new [{checkpoint}]",
                self.local_checkpoint_of_safe_commit
            )));
        }
        self.local_checkpoint_of_safe_commit = checkpoint;
        Ok(())
    }

    /// `DefaultTranslogDeletionPolicy.minTranslogGenRequired`, `readers`
    /// oldest first.
    pub(crate) fn min_generation_required(
        &self,
        readers: &[GenerationInfo],
        writer: GenerationInfo,
    ) -> i64 {
        let by_size = self.min_generation_by_size(readers, writer);
        let by_size = by_size.unwrap_or(i64::MAX);
        by_size.max(self.min_generation_by_total_files(readers, writer))
    }

    /// `getMinTranslogGenBySize`; `None` when size retention is off.
    fn min_generation_by_size(
        &self,
        readers: &[GenerationInfo],
        writer: GenerationInfo,
    ) -> Option<i64> {
        let retention = u64::try_from(self.retention_size_in_bytes).ok()?;
        let mut total = writer.size_in_bytes;
        let mut min = writer.generation;
        for reader in readers.iter().rev() {
            if total >= retention {
                break;
            }
            total = total.saturating_add(reader.size_in_bytes);
            min = reader.generation;
        }
        Some(min)
    }

    /// `getMinTranslogGenByTotalFiles`.
    fn min_generation_by_total_files(
        &self,
        readers: &[GenerationInfo],
        writer: GenerationInfo,
    ) -> i64 {
        let mut min = writer.generation;
        let mut files = 1i32;
        for reader in readers.iter().rev() {
            if files >= self.retention_total_files {
                break;
            }
            files = files.saturating_add(1);
            min = reader.generation;
        }
        min
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gens() -> (Vec<GenerationInfo>, GenerationInfo) {
        let readers = (1..=4)
            .map(|g| GenerationInfo {
                generation: g,
                size_in_bytes: 100,
            })
            .collect();
        (
            readers,
            GenerationInfo {
                generation: 5,
                size_in_bytes: 50,
            },
        )
    }

    // Ported from TranslogDeletionPolicyTests: size, file-count and both.
    #[test]
    fn size_and_file_count_retention_pick_the_oldest_generation_they_need() {
        let (readers, writer) = gens();
        let off = DeletionPolicy::default();
        assert_eq!(off.min_generation_required(&readers, writer), i64::MAX);
        // Java takes the higher of the two: a file count of 0 keeps nothing.
        let by_size = DeletionPolicy {
            retention_size_in_bytes: 200,
            ..off
        };
        assert_eq!(by_size.min_generation_required(&readers, writer), 5);
        let by_size_many_files = DeletionPolicy {
            retention_size_in_bytes: 200,
            retention_total_files: 100,
            ..off
        };
        assert_eq!(
            by_size_many_files.min_generation_required(&readers, writer),
            3
        );
        let by_size_zero = DeletionPolicy {
            retention_size_in_bytes: 0,
            ..off
        };
        assert_eq!(by_size_zero.min_generation_required(&readers, writer), 5);
        let by_files = DeletionPolicy {
            retention_total_files: 3,
            ..off
        };
        assert_eq!(by_files.min_generation_required(&readers, writer), i64::MAX);
        let both = DeletionPolicy {
            retention_size_in_bytes: 1000,
            retention_total_files: 2,
            ..off
        };
        assert_eq!(both.min_generation_required(&readers, writer), 4);
        let size_wins = DeletionPolicy {
            retention_size_in_bytes: 120,
            retention_total_files: 3,
            ..off
        };
        assert_eq!(size_wins.min_generation_required(&readers, writer), 4);
    }

    #[test]
    fn the_safe_commit_checkpoint_never_goes_backwards() {
        let mut p = DeletionPolicy::default();
        p.set_local_checkpoint_of_safe_commit(5).unwrap();
        p.set_local_checkpoint_of_safe_commit(5).unwrap();
        assert!(p.set_local_checkpoint_of_safe_commit(4).is_err());
        assert_eq!(p.local_checkpoint_of_safe_commit(), 5);
    }
}
