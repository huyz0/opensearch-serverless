//! The options a shard is built with that reach its indexer.

use std::sync::Arc;

use oss_ext::analyzer::Analyze;

use super::Shard;

impl Shard<'_> {
    /// Stores each document's `_source` with its vectors masked when `on`:
    /// for a writer [`knn::open_writer`](crate::index::knn::open_writer) opened as derived.
    #[must_use]
    pub fn with_derived_source(mut self, on: bool) -> Self {
        self.indexer = std::mem::take(&mut self.indexer).with_derived_source(on);
        self
    }

    /// Resolves the `model_id` of each model-mapped vector field through
    /// `models`, the node's resident models.
    #[must_use]
    pub fn with_models(mut self, models: Arc<dyn oss_doc::lucene::ModelLookup>) -> Self {
        self.indexer = std::mem::take(&mut self.indexer).with_models(models);
        self
    }

    /// Indexes the fields whose mapping names an analyzer the index defines
    /// in `index.analysis` with it.
    #[must_use]
    pub fn with_analysis(mut self, registry: Arc<oss_doc::lucene::custom::Registry>) -> Self {
        self.indexer = std::mem::take(&mut self.indexer).with_analysis(registry);
        self
    }

    /// Indexes the fields whose mapping names `name` as their analyzer with
    /// `module`, the module a pin loaded, never with the built-in analyzer.
    #[must_use]
    pub fn with_module(mut self, name: &str, module: Arc<dyn Analyze>) -> Self {
        self.indexer = std::mem::take(&mut self.indexer).with_module(name, module);
        self
    }
}
