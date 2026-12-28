//! What a forwarded bulk carries past the Java layout: each operation's
//! client version and the migration run that sends it. Written only when
//! something is set, so a Java peer, which refuses a message it did not
//! read whole, is sent its own layout.

use super::BulkRequest;
use crate::error::WireError;
use crate::stream::{Input, Output};

/// A version a write gives, and how the target compares it with its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Versioned {
    /// `version_type=external`: the write needs a higher version.
    External(i64),
    /// `version_type=external_gte`: an equal version is accepted too.
    ExternalGte(i64),
}

/// The extension's tag for an operation with no version of its own.
const NO_VERSION: u8 = 0;
/// The extension's tag for [`Versioned::External`].
const EXTERNAL: u8 = 1;
/// The extension's tag for [`Versioned::ExternalGte`].
const EXTERNAL_GTE: u8 = 2;

impl BulkRequest<'_> {
    /// Whether the request carries anything the Java layout cannot: only
    /// such a request has the extension, so a Java peer reads every other
    /// one whole.
    pub fn extended(&self) -> bool {
        self.migration.is_some() || self.operations.iter().any(|op| op.version.is_some())
    }

    /// The trailing extension, when [`Self::extended`]: the migration
    /// generation plus one (0 for none), then each operation's version tag
    /// and, for a tag past [`NO_VERSION`], its version.
    pub(super) fn write_extension(&self, out: &mut Output<'_>) -> Result<(), WireError> {
        if !self.extended() {
            return Ok(());
        }
        let generation = self.migration.map_or(0, |g| g.saturating_add(1));
        out.vlong(i64::try_from(generation).unwrap_or(i64::MAX))?;
        for op in &self.operations {
            match op.version {
                None => out.byte(NO_VERSION)?,
                Some(Versioned::External(v)) => {
                    out.byte(EXTERNAL)?;
                    out.zlong(v)?;
                }
                Some(Versioned::ExternalGte(v)) => {
                    out.byte(EXTERNAL_GTE)?;
                    out.zlong(v)?;
                }
            }
        }
        Ok(())
    }

    /// Reads the extension into `self`, when bytes are left for one.
    pub(super) fn read_extension(&mut self, input: &mut Input<'_>) -> Result<(), WireError> {
        const WHAT: &str = "a forwarded bulk's extension";
        if input.remaining() == 0 {
            return Ok(());
        }
        let generation = input.vlong(WHAT)?;
        self.migration = u64::try_from(generation)
            .ok()
            .and_then(|g| g.checked_sub(1));
        for op in &mut self.operations {
            op.version = match input.byte(WHAT)? {
                NO_VERSION => None,
                EXTERNAL => Some(Versioned::External(input.zlong(WHAT)?)),
                EXTERNAL_GTE => Some(Versioned::ExternalGte(input.zlong(WHAT)?)),
                _ => return Err(WireError::malformed(WHAT, "an unknown version tag")),
            };
        }
        input.finish(WHAT)
    }
}
