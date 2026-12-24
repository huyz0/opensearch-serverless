//! Why a stock shard message could not be read or written.

use std::fmt;

use oss_transport::WireError;

/// A stock shard message failure.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// The bytes break the stream encoding, or end early.
    Wire(WireError),
    /// A variant this crate does not port: a named writeable, an enum
    /// value or a field it cannot decode without guessing. Stock writes
    /// most variants with no length prefix, so it cannot be skipped.
    Unsupported {
        /// What was being read or written.
        what: &'static str,
        /// The variant's name as stock names it, or its wire id.
        name: String,
    },
}

impl Error {
    /// An unsupported variant of `what`, named `name`.
    pub fn unsupported(what: &'static str, name: impl Into<String>) -> Self {
        Self::Unsupported {
            what,
            name: name.into(),
        }
    }

    /// A value that breaks the encoding's rule.
    pub const fn malformed(what: &'static str, reason: &'static str) -> Self {
        Self::Wire(WireError::Malformed { what, reason })
    }
}

impl From<WireError> for Error {
    fn from(error: WireError) -> Self {
        Self::Wire(error)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wire(error) => error.fmt(f),
            Self::Unsupported { what, name } => write!(f, "{what} [{name}] is not supported"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Wire(error) => Some(error),
            Self::Unsupported { .. } => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_names_the_variant() {
        let error = Error::unsupported("a query builder", "script_score");
        assert_eq!(
            error.to_string(),
            "a query builder [script_score] is not supported"
        );
        let wire = Error::malformed("a shard id", "negative");
        assert_eq!(wire.to_string(), "a shard id is malformed: negative");
        assert!(std::error::Error::source(&wire).is_some());
        assert!(std::error::Error::source(&error).is_none());
        assert_eq!(
            Error::from(WireError::Truncated { what: "x" }).to_string(),
            "x is truncated"
        );
    }
}
