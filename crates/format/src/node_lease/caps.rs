//! A lease's `caps`: what this build of a node serves, for a check that
//! every live node can serve a feature before it is used, from the leases
//! already read. The Rust node's own field: the Java skips it as unknown,
//! so a Java lease, or one from a build before the field, has no
//! capability. Read leniently: an unknown word is skipped, and a value of
//! another shape reads as none.

use crate::error::FormatError;
use crate::json::out::Out;
use crate::json::{Reader, Token};

/// What a node serves, of the capabilities a lease can name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Caps {
    /// Indices whose storage mode is `ebs`: segments durable on node disks.
    pub ebs: bool,
}

impl Caps {
    /// What this build serves.
    pub const THIS_BUILD: Self = Self { ebs: true };
}

/// Writes the field when the lease names any capability.
pub(super) fn write(out: &mut Out<'_>, caps: Caps) {
    if caps.ebs {
        out.start_array_field("caps");
        out.string("ebs");
        out.end_array();
    }
}

/// Reads the field: an array of words, of which only known ones count.
pub(super) fn read(json: &mut Reader<'_>) -> Result<Caps, FormatError> {
    let first = json.expect_token()?;
    if first != Token::StartArray {
        json.skip_after(&first)?;
        return Ok(Caps::default());
    }
    let mut caps = Caps::default();
    loop {
        match json.expect_token()? {
            Token::EndArray => return Ok(caps),
            Token::Str(word) if word.as_ref() == "ebs" => caps.ebs = true,
            other => json.skip_after(&other)?,
        }
    }
}
