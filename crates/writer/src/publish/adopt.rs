//! A publisher that starts from a commit adopted from a predecessor's log
//! (docs/specs/open-from-logged-commit).

use super::PublishError;
use super::publisher::ShardPublisher;
use super::register::last_of;
use oss_format::CommitManifest;

use crate::boot_clock::BootInstant;

impl ShardPublisher {
    /// Makes `manifest`, read at register `generation`, the commit this
    /// publisher builds on: its next publish uploads only what the manifest
    /// does not name and swaps over `generation`. That publish is the only
    /// one that may use it: a lost swap is [`PublishError::AdoptionLost`],
    /// not retried, and a swap after the oldest pack's `packed_at` is past the
    /// swap deadline is [`PublishError::PackExpired`]. Staged sequence
    /// numbers continue above the manifest's.
    ///
    /// # Errors
    ///
    /// [`PublishError::Format`] or [`PublishError::Unusable`] for a manifest
    /// this writer cannot build on; nothing is adopted then.
    pub fn adopt_commit(
        &mut self,
        manifest: &[u8],
        generation: u64,
        packed_at: BootInstant,
    ) -> Result<(), PublishError> {
        let last = last_of(manifest, generation)?;
        let parsed = CommitManifest::parse(manifest)?;
        self.sequence = self.sequence.max(parsed.stage_sequence);
        self.last = Some(last);
        self.adopted = Some(packed_at);
        Ok(())
    }

    /// Makes `manifest`, read at register `generation`, the commit a shard
    /// handed to this writer builds on. Unlike [`Self::adopt_commit`] it is
    /// not spent by one publish: a publish that fails before its swap (an
    /// upload error, say) leaves it for the next, however late, since the
    /// register names its packs. A swap lost over it is
    /// [`PublishError::AdoptionLost`], and so is every publish after it,
    /// so no publish ever reads the moved register and writes over it.
    ///
    /// # Errors
    ///
    /// As [`Self::adopt_commit`].
    pub fn adopt_handed(&mut self, manifest: &[u8], generation: u64) -> Result<(), PublishError> {
        let last = last_of(manifest, generation)?;
        let parsed = CommitManifest::parse(manifest)?;
        self.sequence = self.sequence.max(parsed.stage_sequence);
        self.last = Some(last);
        self.adopted = None;
        self.strict = true;
        Ok(())
    }

    /// Whether a commit adopted by [`Self::adopt_handed`] was lost before a
    /// swap landed over it: this publisher then publishes nothing more.
    #[must_use]
    pub fn adoption_lost(&self) -> bool {
        self.strict && self.last.is_none()
    }

    /// Forgets a commit adopted from a predecessor's log that no publish
    /// used: the next publish builds on the register.
    pub fn drop_adopted(&mut self) {
        if self.adopted.take().is_some() {
            // A commit kept short over the adopted one goes with it.
            self.last = None;
            self.staged = None;
        }
    }

    /// Whether a commit adopted from a predecessor's log waits for this
    /// publisher's next publish.
    #[must_use]
    pub fn has_adopted(&self) -> bool {
        self.adopted.is_some()
    }
}
