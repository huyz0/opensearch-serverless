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
    /// The route node's check of a stock cluster: a node built with every
    /// role, which owns that check when rendezvous placement picks it
    /// among the live nodes that name this.
    pub stock_route: bool,
}

impl Caps {
    /// What this build serves.
    pub const THIS_BUILD: Self = Self {
        ebs: true,
        stock_route: false,
    };
}

/// Writes the field when the lease names any capability.
pub(super) fn write(out: &mut Out<'_>, caps: Caps) {
    if caps.ebs || caps.stock_route {
        out.start_array_field("caps");
        if caps.ebs {
            out.string("ebs");
        }
        if caps.stock_route {
            out.string("stock_route");
        }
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
            Token::Str(word) if word.as_ref() == "stock_route" => caps.stock_route = true,
            other => json.skip_after(&other)?,
        }
    }
}
