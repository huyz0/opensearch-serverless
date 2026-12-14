//! The analyzers an index defines in `index.analysis`, held with its
//! metadata so a query is analysed as its documents were
//! ([ADR 0211](../../../docs/adr/0211-custom-analyzers-are-built-from-the-stock-analysis-settings.md)).

use std::sync::{Arc, OnceLock};

use oss_doc::lucene::custom::Registry;
use oss_doc::mapping::TextInterner;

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
        let bad = |e: oss_doc::lucene::custom::AnalysisError| {
            // ALLOC: error path; one message.
            ReaderError::Mapping(MappingError(format!("index.analysis: {e}")))
        };
        // An index defines the same analyzers in each of its shards: they
        // share one registry while any holds it, as they share a mapping.
        let Ok(text) = std::str::from_utf8(settings) else {
            return oss_doc::lucene::custom::from_descriptor(settings)
                .map_err(bad)
                .map(|r| Self(r.map(Arc::new)));
        };
        static SHARED: OnceLock<TextInterner<Registry>> = OnceLock::new();
        let shared = SHARED.get_or_init(TextInterner::new);
        // A descriptor that defines none is not stored.
        let mut none = false;
        let built = shared.get_with(text, |t| {
            match oss_doc::lucene::custom::from_descriptor(t.as_bytes()) {
                Ok(Some(r)) => Ok(r),
                Ok(None) => {
                    none = true;
                    Err(None)
                }
                Err(e) => Err(Some(e)),
            }
        });
        match built {
            Ok(r) => Ok(Self(Some(r))),
            Err(None) if none => Ok(Self(None)),
            // ALLOC: error path; empty, only for a case the builder cannot reach.
            Err(e) => Err(e.map_or_else(|| ReaderError::Mapping(MappingError(String::new())), bad)),
        }
    }

    /// The registry, when the index defines analyzers.
    pub fn registry(&self) -> Option<&Registry> {
        self.0.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WITH: &[u8] = br#"{"index.analysis.analyzer.a.type":"custom","index.analysis.analyzer.a.tokenizer":"standard","index.number_of_shards":"3"}"#;

    #[test]
    fn shards_of_one_descriptor_share_one_registry() {
        let a = Defined::of(Some(WITH)).expect("builds");
        let b = Defined::of(Some(WITH)).expect("builds");
        let (Some(x), Some(y)) = (&a.0, &b.0) else {
            panic!("an index that defines an analyzer holds a registry");
        };
        assert!(Arc::ptr_eq(x, y));
        assert!(x.get("a").is_some());
        // Another descriptor builds its own.
        let other = br#"{"index.analysis.analyzer.b.type":"custom","index.analysis.analyzer.b.tokenizer":"standard"}"#;
        let c = Defined::of(Some(other)).expect("builds");
        assert!(c.0.as_ref().is_some_and(|r| !Arc::ptr_eq(r, x)));
    }

    #[test]
    fn a_descriptor_without_analysis_holds_none_and_a_bad_one_is_refused() {
        assert!(Defined::of(None).expect("none").0.is_none());
        assert!(
            Defined::of(Some(br#"{"index.number_of_shards":"1"}"#))
                .expect("none")
                .0
                .is_none()
        );
        let ext = br#"{"index.analysis.analyzer.ext_x.type":"serverless_module"}"#;
        assert!(Defined::of(Some(ext)).expect("pins only").0.is_none());
        let bad = br#"{"index.analysis.analyzer.a.type":"nope"}"#;
        assert!(Defined::of(Some(bad)).is_err());
        assert!(Defined::of(Some(bad)).is_err(), "a failure is not stored");
    }
}
