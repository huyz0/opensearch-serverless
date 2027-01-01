//! An alias or data stream arriving in a slot move: created here as the
//! source published it, its place checked in the arriving form.

use oss_format::AliasRecord;

use super::AliasMutations;
use crate::error::MetaError;

impl AliasMutations<'_> {
    /// [`AliasMutations::create_alias`] for an alias or data stream a slot
    /// move carries here: the reservation's create asks the place check's
    /// arriving form, which lets a name in a slot moving to this cluster
    /// be created; the rest (each member's hint, the publishing swap) is
    /// the same.
    ///
    /// # Errors
    ///
    /// As [`AliasMutations::create_alias`].
    pub fn create_alias_arriving(&mut self, alias: &AliasRecord<'_>) -> Result<u64, MetaError> {
        self.recover(&alias.name)?;
        let alias = alias.clone().into_owned();
        let pending = alias
            .preparing(alias.indices.clone(), self.deadline(), true)
            .ok_or(MetaError::InvalidArgument(
                "an alias to create must have no mutation pending",
            ))?;
        let reserved =
            self.descriptors
                .create_alias_arriving(&pending, self.now(), self.write_buf.bytes())?;
        self.publish(&pending, &alias, reserved)?
            .ok_or(MetaError::Superseded)
    }
}
