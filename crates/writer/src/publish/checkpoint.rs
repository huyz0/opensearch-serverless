//! A publisher's staged commit: turning staging on, and writing the register
//! as a checkpoint (see [`super::staging`]).

use std::time::Duration;

use oss_blob::SwapOutcome;
use oss_format::ManifestEntry;

use super::PublishError;
use super::gate::GateCommit;
use super::packed::expired;
use super::publisher::{Published, ShardPublisher};
use super::register::Last;
use super::staging::due;

impl ShardPublisher {
    /// Turns commit staging on for the next publishes (`Some`, the checkpoint
    /// age) or off (`None`, the default). What is staged stays until a
    /// publish or a flush writes it.
    pub fn use_staging(&mut self, checkpoint: Option<Duration>) {
        self.staging = checkpoint;
    }

    /// Whether a commit is staged: the register is behind this publisher.
    #[must_use]
    pub fn has_staged(&self) -> bool {
        self.staged.is_some()
    }

    /// How old the oldest staged commit is: the age of the oldest pack it
    /// names, or of the first commit staged; `None` when nothing is staged.
    #[must_use]
    pub fn staged_age(&self) -> Option<Duration> {
        self.staged.as_ref().map(|s| s.oldest.elapsed())
    }

    /// Writes the staged commit when the oldest staged commit has reached the
    /// checkpoint age; `None` when nothing is staged or it is not due yet.
    ///
    /// # Errors
    ///
    /// As [`Self::flush_staged`].
    pub fn flush_due(&mut self) -> Result<Option<Published>, PublishError> {
        let Some(age) = self.staging else {
            return Ok(None);
        };
        match &self.staged {
            Some(staged) if due(staged.oldest.elapsed(), age) => self.flush_staged(),
            _ => Ok(None),
        }
    }

    /// Writes the staged commit to the register, whatever its age: one swap
    /// over the generation this publisher last wrote and no upload.
    ///
    /// # Errors
    ///
    /// [`PublishError::PackExpired`] when the commit is past the pack
    /// deadline (it is dropped, and the next publish uploads its files
    /// again), [`PublishError::Stale`] when a newer term holds the register,
    /// [`PublishError::CopiesShort`] (the commit stays staged) or
    /// [`PublishError::CopiesStale`] from the copy gate, and the store's
    /// failures.
    pub fn flush_staged(&mut self) -> Result<Option<Published>, PublishError> {
        if self.adoption_lost() {
            return Err(PublishError::AdoptionLost);
        }
        let Some(staged) = self.staged.take() else {
            return Ok(None);
        };
        let Some(last) = self.last.clone() else {
            // The register this commit stands on is no longer known: dropped.
            return Err(PublishError::PackExpired);
        };
        if expired(staged.oldest.elapsed(), self.swap_deadline) {
            self.last = None;
            return Err(PublishError::PackExpired);
        }
        let gated = !staged.writer.is_empty();
        if gated && !self.gate_ready() {
            self.staged = Some(staged);
            return Err(PublishError::CopiesShort);
        }
        let refs: Vec<ManifestEntry<'_>> = staged
            .files
            .iter()
            .map(|(name, known)| ManifestEntry {
                name,
                location: known.location.clone(),
                length: known.length,
            })
            // ALLOC: a staged commit's files: at most manifest::MAX_FILES entries.
            .collect();
        let commit = GateCommit {
            term: staged.term,
            generation: last.generation,
            entries: &refs,
            source: None,
            claim: false,
        };
        let swapped = self.swap_commit(&commit, &staged.manifest, Some(staged.oldest), gated);
        drop(refs);
        let (swapped, named) = match swapped {
            Ok((outcome, named)) => (Ok(outcome), named),
            Err(e) => (Err(e), None),
        };
        let swapped = match swapped {
            Err(PublishError::CopiesShort) => {
                // Nothing was swapped: the commit stays staged for the next try.
                self.staged = Some(staged);
                return Err(PublishError::CopiesShort);
            }
            Err(e @ (PublishError::CopiesStale | PublishError::PackExpired)) => {
                self.last = None;
                return Err(e);
            }
            other => other?,
        };
        match swapped {
            SwapOutcome::Applied(now) => {
                self.strict = false;
                self.last = Some(Last {
                    generation: now,
                    term: staged.term,
                    writer: Some(staged.writer),
                    files: staged.files,
                    stage_seq: self.sequence,
                });
                Ok(Some(Published {
                    manifest: named.unwrap_or(staged.manifest),
                    generation: now,
                    // ALLOC: none: the flush uploads nothing.
                    blobs: Vec::new(),
                    superseded: false,
                    staged: false,
                }))
            }
            SwapOutcome::Conflict(_) => {
                self.last = None;
                if self.strict {
                    return Err(PublishError::AdoptionLost);
                }
                // ALLOC: none: the flush uploads nothing, so an empty list.
                self.after_lost_swap(staged.term, Some(&staged.writer), Vec::new())
                    .map(Some)
            }
        }
    }
}
