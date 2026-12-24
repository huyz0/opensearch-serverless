//! What can go wrong reading, writing or applying a cluster state.

use std::fmt;

use oss_transport::WireError;

use crate::custom::CustomScope;

/// A cluster state that cannot be read, written or applied.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateError {
    /// The bytes break the stream encoding, end early, or are too large.
    Wire(WireError),
    /// A custom no registered codec decodes. It has no length prefix, so
    /// nothing after it can be read: the state is refused by its name.
    UnknownCustom {
        /// `Metadata.Custom` or `ClusterState.Custom`.
        scope: CustomScope,
        /// The custom's writeable name.
        name: String,
    },
    /// Two codecs registered for one custom name.
    DuplicateCustom {
        /// The scope.
        scope: CustomScope,
        /// The name registered twice.
        name: String,
    },
    /// A wire version this codec does not speak (it speaks 3.10.0 only).
    UnsupportedVersion {
        /// The unmasked version id.
        id: u32,
    },
    /// A value the stream encodes but this codec does not model, named.
    Unsupported {
        /// What was being read.
        what: &'static str,
        /// Which variant: a type tag, an exception kind, a name.
        detail: String,
    },
    /// A diff that does not apply to the state given.
    DiffMismatch {
        /// What the diff was applied to.
        what: &'static str,
        /// Why it does not apply.
        reason: String,
    },
}

impl StateError {
    pub(crate) fn unsupported(what: &'static str, detail: impl fmt::Display) -> Self {
        Self::Unsupported {
            what,
            detail: detail.to_string(),
        }
    }

    /// A diff that does not apply to `what`, and why.
    pub fn mismatch(what: &'static str, reason: impl fmt::Display) -> Self {
        Self::DiffMismatch {
            what,
            reason: reason.to_string(),
        }
    }

    pub(crate) fn malformed(what: &'static str, reason: &'static str) -> Self {
        Self::Wire(WireError::Malformed { what, reason })
    }
}

impl From<WireError> for StateError {
    fn from(err: WireError) -> Self {
        Self::Wire(err)
    }
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Wire(err) => write!(f, "cluster state wire: {err}"),
            Self::UnknownCustom { scope, name } => {
                write!(
                    f,
                    "unknown {} custom [{name}]: no codec decodes it",
                    scope.java_name()
                )
            }
            Self::DuplicateCustom { scope, name } => {
                write!(f, "{} custom [{name}] registered twice", scope.java_name())
            }
            Self::UnsupportedVersion { id } => {
                write!(
                    f,
                    "cluster state at wire version {id}: only 3.10.0 is spoken"
                )
            }
            Self::Unsupported { what, detail } => write!(f, "{what}: [{detail}] is not supported"),
            Self::DiffMismatch { what, reason } => {
                write!(f, "diff of {what} does not apply: {reason}")
            }
        }
    }
}

impl std::error::Error for StateError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_error_names_what_failed() {
        let cases = [
            (
                StateError::UnknownCustom {
                    scope: CustomScope::Metadata,
                    name: "index-graveyard".into(),
                },
                "index-graveyard",
            ),
            (StateError::UnsupportedVersion { id: 3_090_099 }, "3090099"),
            (
                StateError::DuplicateCustom {
                    scope: CustomScope::ClusterState,
                    name: "snapshots".into(),
                },
                "registered twice",
            ),
            (StateError::unsupported("a generic value", 28), "[28]"),
            (StateError::mismatch("a cluster state", "uuid x"), "uuid x"),
            (StateError::malformed("a block", "bad level"), "bad level"),
            (
                StateError::from(WireError::Truncated { what: "a shard" }),
                "a shard",
            ),
        ];
        for (err, needle) in cases {
            assert!(err.to_string().contains(needle), "{err}");
        }
    }
}
