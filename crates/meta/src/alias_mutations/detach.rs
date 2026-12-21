//! Dropping a deleted index from the aliases that named it.

use std::borrow::Cow;

use super::{ATTEMPTS, AliasMutations};
use crate::error::MetaError;

/// What one attempt to detach an index from an alias left.
enum Detach {
    /// The alias no longer needs the change.
    Done,
    /// The alias moved: read it again.
    Again,
    /// Its record did not fit and no more memory was granted: left as one
    /// that kept changing.
    Refused,
}

impl AliasMutations<'_> {
    /// Drops the deleted index `name`, whose descriptor listed `aliased_by`,
    /// from every alias that names it, each by its own swap. An alias left
    /// with no other index keeps naming it, so a search through it says the
    /// index is gone. The count of aliases that may still name it because
    /// they kept changing.
    ///
    /// # Errors
    ///
    /// [`MetaError::Blob`] when the store fails.
    pub fn detach_from_aliases(
        &mut self,
        name: &str,
        aliased_by: &[Cow<'_, str>],
    ) -> Result<usize, MetaError> {
        let mut left = 0usize;
        for alias in aliased_by {
            let mut done = false;
            for _ in 0..ATTEMPTS {
                // A step that failed for a record that did not fit runs
                // again once the buffers grew: a read sends nothing first,
                // and an abort it made is read back as done. The index is
                // already deleted, so a growth refused leaves the alias as
                // one that kept changing rather than failing the delete.
                let step = loop {
                    match self.detach_step(name, alias) {
                        Err(e) => match self.grow_after(&e) {
                            Ok(true) => {}
                            Ok(false) => return Err(e),
                            Err(_) => break Detach::Refused,
                        },
                        Ok(step) => break step,
                    }
                };
                match step {
                    Detach::Done => {
                        done = true;
                        break;
                    }
                    Detach::Again => {}
                    Detach::Refused => break,
                }
            }
            if !done {
                left = left.saturating_add(1);
            }
        }
        Ok(left)
    }

    /// One attempt to drop the deleted index `name` from `alias`.
    fn detach_step(&mut self, name: &str, alias: &str) -> Result<Detach, MetaError> {
        let read = self.read(alias)?;
        let Some(record) = read.alias else {
            return Ok(Detach::Done);
        };
        if record.mutation_pending() && record.protects_hint(name) {
            self.abort(&record, read.generation)?;
            return Ok(Detach::Again);
        }
        if !record.indices.iter().any(|i| i == name) {
            return Ok(Detach::Done);
        }
        let now: Vec<_> = record
            .indices
            .iter()
            .filter(|i| *i != name)
            .cloned()
            // ALLOC: the members but one, bounded by the record.
            .collect();
        if now.is_empty() {
            // The last index: the alias keeps naming it.
            return Ok(Detach::Done);
        }
        let next = record.published().with_members(now);
        Ok(
            match self
                .descriptors
                .update_alias(&next, read.generation, self.write_buf.bytes())?
            {
                Some(_) => Detach::Done,
                None => Detach::Again,
            },
        )
    }
}
