//! Why a mapping could not be read.

use oss_rest::json::JsonError;

/// Why a mapping could not be read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappingError(pub String);

impl std::fmt::Display for MappingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "mapping: {}", self.0)
    }
}

impl From<JsonError> for MappingError {
    fn from(e: JsonError) -> Self {
        // ALLOC: error path; one message.
        MappingError(e.to_string())
    }
}

impl From<crate::dsl::DslError> for MappingError {
    fn from(e: crate::dsl::DslError) -> Self {
        MappingError(e.into_failure().reason)
    }
}
