//! The analyzers an index defines in `index.analysis`, held with its
//! metadata so a query is analysed as its documents were
//! ([ADR 0211](../../../docs/adr/0211-custom-analyzers-are-built-from-the-stock-analysis-settings.md)).

use std::sync::Arc;

use oss_doc::lucene::custom::Registry;

use crate::error::ReaderError;
use crate::mapping::MappingError;

/// The registry of an index, none for an index that defines no analyzer.
/// Two are equal when they define the same names.
#[derive(Clone, Default)]
pub struct Defined(pub Option<Arc<Registry>>);

impl std::fmt::Debug for Defined {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list()
            .entries(self.0.iter().flat_map(|r| r.names()))
            .finish()
    }
}

impl PartialEq for Defined {
    fn eq(&self, other: &Self) -> bool {
        let mut a = self
            .0
            .iter()
            .flat_map(|r| r.names().chain(r.normalizer_names()));
        let mut b = other
            .0
            .iter()
            .flat_map(|r| r.names().chain(r.normalizer_names()));
        loop {
            match (a.next(), b.next()) {
                (None, None) => return true,
                (x, y) if x == y => {}
                _ => return false,
            }
        }
    }
}

impl Eq for Defined {}

impl Defined {
    /// The analyzers the descriptor's settings define.
    ///
    /// # Errors
    ///
    /// [`ReaderError::Mapping`] when they do not build: the index is not
    /// opened, never searched with the standard analyzer.
    pub fn of(settings: Option<&[u8]>) -> Result<Self, ReaderError> {
        let Some(settings) = settings else {
            return Ok(Self(None));
        };
        oss_doc::lucene::custom::from_descriptor(settings)
            // ALLOC: error path; one message.
            .map_err(|e| ReaderError::Mapping(MappingError(format!("index.analysis: {e}"))))
            .map(|r| Self(r.map(Arc::new)))
    }

    /// The registry, when the index defines analyzers.
    pub fn registry(&self) -> Option<&Registry> {
        self.0.as_deref()
    }
}
