//! A new document's parse, with its percolator value checked by the node's
//! query parser, as `PercolatorFieldMapper.parse` checks it.

use std::sync::Arc;

use oss_doc::document::{self, ParsedDocument, PercolatorAnalyzer, PercolatorPolicy};

use super::{Refused, Shard};

impl Shard<'_> {
    /// Checks each percolator value with `analyzer`, the node's query
    /// parser. Without one, a document with a percolator value is refused.
    #[must_use]
    pub fn with_percolator(mut self, analyzer: Arc<dyn PercolatorAnalyzer>) -> Self {
        self.percolator = Some(analyzer);
        self
    }

    /// The parse of a document written to this shard: its routing checked
    /// and its percolator value checked, or refused without an analyzer.
    pub(super) fn parse_new(
        &self,
        id: &str,
        routing: Option<&str>,
        source: &[u8],
    ) -> Result<ParsedDocument, Refused> {
        let policy = match &self.percolator {
            Some(analyzer) => PercolatorPolicy::Checked(analyzer.as_ref()),
            None => PercolatorPolicy::Refused,
        };
        document::parse_checked_with_knn(&self.mapping, id, routing, source, policy, self.index_knn)
            .map_err(Refused::Mapping)
    }
}
