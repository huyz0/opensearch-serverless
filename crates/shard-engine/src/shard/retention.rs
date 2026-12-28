//! The version visible to conflict checks and the last committed reader.

use super::{Current, MappingError, Refused, Shard, lookup};

impl Shard<'_> {
    /// Keeps delete versions for the configured time. `None` expires them
    /// immediately, matching `index.gc_deletes: -1`.
    #[must_use]
    pub fn with_gc_deletes(mut self, millis: Option<u64>) -> Self {
        self.gc_deletes_millis = millis;
        self
    }

    pub(super) fn current(&self, id: &str, uid: &[u8]) -> Result<Option<Current>, Refused> {
        if let Some(current) =
            self.versions
                .lookup_with_retention(id, (self.clock)(), self.gc_deletes_millis)
        {
            return Ok(current);
        }
        self.committed_current(uid)
    }

    pub(super) fn committed_current(&self, uid: &[u8]) -> Result<Option<Current>, Refused> {
        match &self.reader {
            Some(r) => {
                lookup::find(r, uid).map_err(|e| Refused::Mapping(MappingError::illegal_state(&e)))
            }
            None => Ok(None),
        }
    }
}
