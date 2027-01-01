//! How an executor refuses: the Java exception it would throw.

use std::fmt;

use oss_stock_cluster_state::customs::common::Index;

/// The Java exception class of a refusal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Kind {
    /// `IndexNotFoundException`, for the index it names.
    IndexNotFound,
    /// `IllegalArgumentException`.
    IllegalArgument,
    /// `SnapshotInProgressException`.
    SnapshotInProgress,
}

impl Kind {
    /// The Java class's simple name.
    pub fn java_class(self) -> &'static str {
        match self {
            Self::IndexNotFound => "IndexNotFoundException",
            Self::IllegalArgument => "IllegalArgumentException",
            Self::SnapshotInProgress => "SnapshotInProgressException",
        }
    }
}

/// The exception a refusal carries as its cause.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cause {
    /// The Java class's simple name.
    pub class: &'static str,
    /// Its message.
    pub message: String,
}

/// A refusal, as the Java executor throws it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The exception's class.
    pub kind: Kind,
    /// Its message.
    pub message: String,
    /// The index it names, when it names one: its name and uuid are the
    /// `opensearch.index` and `opensearch.index_uuid` metadata
    /// (`setIndex(Index)`).
    pub index: Option<Index>,
    /// Its cause, when it has one.
    pub cause: Option<Cause>,
}

impl Failure {
    /// A refusal with no index and no cause.
    pub(crate) fn new(kind: Kind, message: String) -> Self {
        Self {
            kind,
            message,
            index: None,
            cause: None,
        }
    }

    /// `new IndexNotFoundException(index[, cause])`: "no such index [name]".
    pub(crate) fn index_not_found(index: &Index, cause: Option<Cause>) -> Self {
        Self {
            kind: Kind::IndexNotFound,
            // ALLOC: one message per refusal.
            message: format!("no such index [{}]", index.name),
            // ALLOC: the name and uuid of the index refused.
            index: Some(index.clone()),
            cause,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.kind.java_class(), self.message)?;
        if let Some(cause) = &self.cause {
            write!(f, " (caused by {}: {})", cause.class, cause.message)?;
        }
        Ok(())
    }
}

impl std::error::Error for Failure {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_prints_its_class_message_and_cause() {
        let plain = Failure::new(Kind::IllegalArgument, "bad".to_owned());
        assert_eq!(plain.to_string(), "IllegalArgumentException: bad");
        let logs = Index {
            name: "logs".to_owned(),
            uuid: "u".to_owned(),
        };
        let caused = Failure::index_not_found(
            &logs,
            Some(Cause {
                class: "IllegalStateException",
                message: "why".to_owned(),
            }),
        );
        assert_eq!(
            caused.to_string(),
            "IndexNotFoundException: no such index [logs] (caused by IllegalStateException: why)"
        );
        assert_eq!(caused.index, Some(logs));
        assert_eq!(
            Kind::SnapshotInProgress.java_class(),
            "SnapshotInProgressException"
        );
    }
}
