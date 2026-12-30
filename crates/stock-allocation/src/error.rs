//! Why an allocation step was refused.

use std::fmt;

/// An allocation step the routing core cannot take. Each maps to the
/// exception or assertion Java would hit.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AllocationError {
    /// The metadata has no index of that name and uuid
    /// (`IndexNotFoundException` from `getIndexSafe`).
    IndexNotFound {
        /// The index name.
        index: String,
    },
    /// A started shard that is not an initializing copy in the routing
    /// table (Java asserts this; its callers filter such entries).
    NotInitializing {
        /// The shard, `[name][id]`.
        shard: String,
        /// The allocation id asked for.
        allocation_id: String,
    },
    /// A setting whose value does not parse (`IllegalArgumentException`).
    Setting {
        /// The setting.
        key: String,
        /// Java's message.
        message: String,
    },
    /// Something the routing core does not do yet, by name.
    Unsupported {
        /// What.
        what: &'static str,
        /// Which.
        detail: String,
    },
    /// The routing table contradicts itself (a Java assertion).
    Inconsistent {
        /// What was found.
        detail: String,
    },
}

impl AllocationError {
    pub(crate) fn setting(key: &str, message: String) -> Self {
        Self::Setting {
            key: key.to_owned(),
            message,
        }
    }

    pub(crate) fn inconsistent(detail: impl Into<String>) -> Self {
        Self::Inconsistent {
            detail: detail.into(),
        }
    }

    pub(crate) fn unsupported(what: &'static str, detail: impl Into<String>) -> Self {
        Self::Unsupported {
            what,
            detail: detail.into(),
        }
    }
}

impl fmt::Display for AllocationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IndexNotFound { index } => write!(f, "no such index [{index}]"),
            Self::NotInitializing {
                shard,
                allocation_id,
            } => write!(
                f,
                "{shard} has no initializing copy with allocation id [{allocation_id}] to start"
            ),
            Self::Setting { message, .. } => f.write_str(message),
            Self::Unsupported { what, detail } => write!(f, "{what} is not supported: {detail}"),
            Self::Inconsistent { detail } => write!(f, "inconsistent routing: {detail}"),
        }
    }
}

impl std::error::Error for AllocationError {}
