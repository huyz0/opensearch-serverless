//! Which analyzer indexes a field: the one its mapping names, from the index's
//! definitions, a pinned module or the built-ins, else `standard`.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use oss_ext::analyzer::Analyze;

use crate::mapping::MappingError;

use super::{Indexer, custom};

impl Indexer {
    /// Analyzes a field whose mapping names `name` with `analyzer`, the
    /// module a pin loaded, in place of the built-in analyzer.
    #[must_use]
    pub fn with_module(mut self, name: &str, analyzer: Arc<dyn Analyze>) -> Self {
        // ALLOC: one entry a pin.
        self.modules.insert(name.to_owned(), analyzer);
        self
    }

    /// Analyzes a field whose mapping names an analyzer `registry` defines
    /// with it, as a built-in analyzer of that name would.
    #[must_use]
    pub fn with_analysis(mut self, registry: Arc<custom::Registry>) -> Self {
        self.custom = Some(registry);
        self
    }

    /// The analyzer a field that names `named` is indexed with.
    ///
    /// # Errors
    ///
    /// A name nothing here resolves is refused, never indexed with the
    /// standard analyzer: this indexer was not given the analyzers its index
    /// defines.
    pub(super) fn analyzer_named(&self, named: Option<&str>) -> Result<&Analyzer, MappingError> {
        let Some(a) = named else {
            return Ok(&self.analyzer);
        };
        if let Some(found) = self
            .custom
            .as_deref()
            .and_then(|c| c.get(a))
            .or_else(|| self.builtin.get(a))
        {
            return Ok(found);
        }
        if matches!(a, "default" | "standard")
            || self.modules.contains_key(a)
            || a.starts_with(oss_ext::pin::NAME_PREFIX)
        {
            return Ok(&self.analyzer);
        }
        // ALLOC: error path; one message.
        Err(MappingError::illegal_state(&format!(
            "analyzer [{a}] is not available to this indexer"
        )))
    }
}
