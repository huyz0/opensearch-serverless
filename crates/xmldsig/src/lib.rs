//! A strict XML parser, exclusive canonicalisation and enveloped XML-DSig verification, for the
//! one narrow profile SAML responses use (docs/adr/0146). Sans-IO: the caller hands in bytes and
//! keys; nothing here reads a file or the network.

mod c14n;
mod key;
mod parse;
mod tree;
mod verify;

pub use c14n::{EXC_C14N, exclusive};
pub use key::{Algorithm, PublicKey};
pub use tree::{Attr, Document, Element, Kind, Limits, Name, Node, XML_NS};
pub use verify::{DSIG_NS, unique_ids, verify_enveloped};

/// Why input was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The input is not well-formed XML.
    Syntax(&'static str),
    /// The input uses a construct the profile refuses.
    Refused(&'static str),
    /// The input is past a limit.
    Limit(&'static str),
    /// A certificate or key is unusable.
    Key(&'static str),
    /// The signature does not verify.
    Invalid(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Syntax(w) => write!(f, "malformed XML: {w}"),
            Self::Refused(w) => write!(f, "refused: {w}"),
            Self::Limit(w) => write!(f, "too large: {w}"),
            Self::Key(w) => write!(f, "unusable key: {w}"),
            Self::Invalid(w) => write!(f, "invalid signature: {w}"),
        }
    }
}

impl std::error::Error for Error {}
