//! A lease's `lifetime_millis` (docs/specs/zone-loss-takeover): the lifetime
//! the writer stamped on this renewal, so a peer reads when the lease was
//! last renewed as the expiry minus this, not minus its own lease time. The
//! Rust node's own field: the Java skips it as unknown
//! (`fixtures/node-leases/newer.txt`). It is written only when set, so a
//! lease without it is byte-identical to before. It is read leniently: a
//! value that is not a positive whole number reads as not said; a repeated
//! field is refused, as for every lease field.

use crate::error::FormatError;
use crate::json::out::Out;
use crate::json::{Reader, Token};

/// Writes the field when set.
pub(super) fn write(out: &mut Out<'_>, lifetime: Option<i64>) {
    if let Some(millis) = lifetime {
        out.int_field("lifetime_millis", millis);
    }
}

/// Reads the field: `None` for anything but a positive whole number.
pub(super) fn read(json: &mut Reader<'_>) -> Result<Option<i64>, FormatError> {
    let first = json.expect_token()?;
    if let Token::Int(n) = first {
        return Ok((n > 0).then_some(n));
    }
    json.skip_after(&first)?;
    Ok(None)
}
