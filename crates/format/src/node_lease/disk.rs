//! A lease's `disk` (docs/specs/ebs-disk-weights): how full a holder's disk
//! is against the cluster's disk watermarks, which steers new holder picks.
//! The Rust node's own field: the Java skips it as unknown. It is written
//! only when not `Ok`, so a lease without it is byte-identical to before,
//! and before `copies_short`, so cutting that field to fit never cuts it.
//! It is read leniently: a value of another shape reads as `High`.

use crate::error::FormatError;
use crate::json::out::Out;
use crate::json::{Reader, Token};

/// How full a node's disk is, from best to worst.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DiskClass {
    /// Under the low watermark.
    #[default]
    Ok,
    /// Past the low watermark: shown, ranked as `Ok`.
    Low,
    /// Past the high watermark: asked last for new copies.
    High,
    /// Past the flood-stage watermark: asked for no new copy.
    Flood,
}

impl DiskClass {
    /// The number a lease carries; 0 for `Ok`, which is not written.
    #[must_use]
    pub const fn wire(self) -> i64 {
        match self {
            Self::Ok => 0,
            Self::Low => 1,
            Self::High => 2,
            Self::Flood => 3,
        }
    }

    /// The class a lease's number names; `High` for one it does not know.
    #[must_use]
    pub const fn from_wire(n: i64) -> Self {
        match n {
            0 => Self::Ok,
            1 => Self::Low,
            3 => Self::Flood,
            _ => Self::High,
        }
    }
}

/// Writes the field unless `Ok`.
pub(super) fn write(out: &mut Out<'_>, class: DiskClass) {
    if class != DiskClass::Ok {
        out.int_field("disk", class.wire());
    }
}

/// Reads the field: any value not a whole number reads as `High`.
pub(super) fn read(json: &mut Reader<'_>) -> Result<DiskClass, FormatError> {
    let first = json.expect_token()?;
    if let Token::Int(n) = first {
        return Ok(DiskClass::from_wire(n));
    }
    json.skip_after(&first)?;
    Ok(DiskClass::High)
}
