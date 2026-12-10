//! A lease's `drain` (docs/specs/ebs-open-items): how far a draining
//! holder's evacuation is, for a controller reading every node's progress
//! from the leases it already reads. The Rust node's own field: the Java
//! skips it as unknown. It is written only while the node drains, so a
//! lease without it is byte-identical to before, and before
//! `copies_short`, so cutting that field to fit never cuts it. It is read
//! leniently: a value of another shape reads as `Evacuating`.

use crate::error::FormatError;
use crate::json::out::Out;
use crate::json::{Reader, Token};

/// How far a draining node's evacuation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DrainPhase {
    /// Draining: other holders are still being asked to keep its shards.
    Evacuating,
    /// Nothing held any more and its record reconciled.
    Drained,
}

impl DrainPhase {
    /// The text a lease carries.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Evacuating => "evacuating",
            Self::Drained => "drained",
        }
    }
}

/// Writes the field when the node drains.
pub(super) fn write(out: &mut Out<'_>, phase: Option<DrainPhase>) {
    if let Some(phase) = phase {
        out.string_field("drain", phase.as_str());
    }
}

/// Reads the field: anything but `"drained"` reads as `Evacuating`.
pub(super) fn read(json: &mut Reader<'_>) -> Result<Option<DrainPhase>, FormatError> {
    let first = json.expect_token()?;
    if let Token::Str(text) = &first
        && text.as_ref() == "drained"
    {
        return Ok(Some(DrainPhase::Drained));
    }
    json.skip_after(&first)?;
    Ok(Some(DrainPhase::Evacuating))
}
