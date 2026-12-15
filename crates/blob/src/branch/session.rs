//! Managed deployment request and storage admission.
use super::*;
impl BranchStore {
    /// Whether this deployment requires a live session at request admission.
    #[must_use]
    pub fn managed(&self) -> bool {
        self.session.is_some()
    }

    /// Check the mounted session even when a response comes from a cache.
    #[must_use]
    pub fn serving(&self) -> bool {
        self.admit().is_ok()
    }

    /// Stop admitting managed branch storage work. Existing operations hold
    /// the durable session through their final backing-store call.
    pub fn drain_session(&self) {
        if let Some(session) = &self.session
            && let Ok(mut guard) = session.lock()
        {
            let last = guard.take();
            drop(guard);
            drop(last);
        }
    }
    pub(super) fn admit(&self) -> BlobResult<Option<Arc<live::Session>>> {
        let Some(session) = &self.session else {
            return Ok(None);
        };
        let held = session
            .lock()
            .map_err(|_| BlobError::Unavailable)?
            .clone()
            .ok_or(BlobError::Unavailable)?;
        match held.check() {
            Ok(()) => {}
            Err(BlobError::NotFound) => {
                // A closed grant cannot become valid again on this mount.
                self.drain_session();
                return Err(BlobError::Unavailable);
            }
            Err(e) => return Err(e),
        }
        Ok(Some(held))
    }
}
