//! A `percolator` field's value, as `PercolatorFieldMapper.parse`
//! (modules/percolator, OpenSearch 3.10.0) reads it: the query is captured
//! whole, checked against the index mapping by the node's query parser, and
//! indexed as `extraction_result:failed`, which makes it a candidate of every
//! percolate query. The query itself stays in `_source`.

use crate::mapping::{Mapping, MappingError};

use super::reader::Tok;
use super::values::FieldValue;
use super::walk::Parser;

/// What `PercolatorFieldMapper` writes for a query whose terms are not
/// extracted: `EXTRACTION_FAILED`.
pub const EXTRACTION_FAILED: &str = "failed";

/// The sub-field that holds the extraction result of the percolator field
/// `field`.
#[must_use]
pub fn extraction_result_field(field: &str) -> String {
    // ALLOC: one field name a percolator value.
    format!("{field}.extraction_result")
}

/// Checks a stored query as `PercolatorFieldMapper.parse` does before it
/// indexes it: parsed and built against the index mapping. The node
/// implements it with the reader's query parser; the writer holds it.
pub trait PercolatorAnalyzer: Send + Sync {
    /// The refusal OpenSearch gives `query`, the JSON value of the
    /// percolator field `field` under `mapping`, if it gives one.
    ///
    /// # Errors
    ///
    /// The exception the Java's parse or build of the query throws.
    fn analyze(&self, mapping: &Mapping, field: &str, query: &str) -> Result<(), MappingError>;
}

/// How a parse treats a percolator value.
#[derive(Clone, Copy, Default)]
pub enum PercolatorPolicy<'p> {
    /// Refused: a writer without a query parser cannot check the query.
    #[default]
    Refused,
    /// Indexed unchecked: a document the writer already accepted, as the
    /// reader's overlay and a replay read it.
    Trusted,
    /// Checked by the analyzer, then indexed.
    Checked(&'p dyn PercolatorAnalyzer),
}

impl Parser<'_, '_> {
    /// The value of the percolator field `full`, at its first token.
    pub(super) fn percolator_value(&mut self, full: &str, tok: Tok) -> Result<(), MappingError> {
        let field = extraction_result_field(full);
        // `context.doc().getField(queryBuilderField.name()) != null`.
        if self.out.fields.iter().any(|(n, _)| *n == field) {
            return Err(MappingError::illegal_argument(
                "a document can only contain one percolator query",
            ));
        }
        // `AbstractQueryBuilder.parseInnerQueryBuilder`: a query is an object.
        if !matches!(tok, Tok::BeginObject) && !matches!(self.percolator, PercolatorPolicy::Trusted)
        {
            return Err(MappingError::of_kind(
                "parsing_exception",
                "[_na] query malformed, must start with start_object",
            ));
        }
        // ALLOC: the query's value, bounded by the document's bytes.
        let query = self.reader.read_value(tok)?;
        match self.percolator {
            PercolatorPolicy::Refused => {
                return Err(MappingError::unsupported(
                    "a [percolator] value on a node built without the reader's query parser",
                ));
            }
            PercolatorPolicy::Trusted => {}
            PercolatorPolicy::Checked(analyzer) => {
                // ALLOC: the query's text, bounded by the document's bytes.
                let text = query.to_json();
                analyzer.analyze(self.mapping, full, &text)?;
            }
        }
        // ALLOC: one field a percolator value, at most one a document.
        self.out
            .fields
            .push((field, FieldValue::Extraction(EXTRACTION_FAILED)));
        Ok(())
    }
}
