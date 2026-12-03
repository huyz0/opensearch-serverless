//! A `percolator` field's value, as `PercolatorFieldMapper.parse` and
//! `processQuery` (modules/percolator, OpenSearch 3.10.0) read it: the query
//! is captured whole, checked against the index mapping by the node's query
//! parser, and indexed with what `QueryAnalyzer` extracts from it: its terms
//! as `f\0v` in `<field>.extracted_terms`, its minimum in
//! `<field>.minimum_should_match_field`, and `complete`, `partial` or
//! `failed` in `<field>.extraction_result`. A query nothing is extracted from
//! is only `failed`, a candidate of every percolate query. The query itself
//! stays in `_source`.

use crate::mapping::{Mapping, MappingError};

use super::reader::Tok;
use super::values::FieldValue;
use super::walk::Parser;

/// What `PercolatorFieldMapper` writes for a query whose terms are not
/// extracted: `EXTRACTION_FAILED`.
pub const EXTRACTION_FAILED: &str = "failed";

/// `EXTRACTION_COMPLETE`: the extracted terms match exactly the query.
pub const EXTRACTION_COMPLETE: &str = "complete";

/// `EXTRACTION_PARTIAL`: a candidate by its terms is still verified.
pub const EXTRACTION_PARTIAL: &str = "partial";

/// `FIELD_VALUE_SEPARATOR`, between a term's field and its bytes.
pub const FIELD_VALUE_SEPARATOR: u8 = 0;

/// What `QueryAnalyzer.analyze` found in a stored query.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Extracted {
    /// `Result.UNKNOWN`: indexed as `failed` alone.
    #[default]
    Unknown,
    /// A result to narrow by.
    Narrowed {
        /// Each term as `(field, bytes)`.
        terms: Vec<(String, Vec<u8>)>,
        /// `verified`: the terms match exactly the query.
        verified: bool,
        /// `matchAllDocs`.
        match_all: bool,
        /// `minimumShouldMatch`.
        msm: i64,
    },
}

/// The sub-field that holds the extraction result of the percolator field
/// `field`.
#[must_use]
pub fn extraction_result_field(field: &str) -> String {
    // ALLOC: one field name a percolator value.
    format!("{field}.extraction_result")
}

/// The sub-field that holds the extracted terms of the percolator field
/// `field`, each as `f\0v`.
#[must_use]
pub fn extracted_terms_field(field: &str) -> String {
    // ALLOC: one field name a percolator value.
    format!("{field}.extracted_terms")
}

/// The sub-field that holds the minimum of extracted terms of the
/// percolator field `field`, as numeric doc values.
#[must_use]
pub fn minimum_should_match_field(field: &str) -> String {
    // ALLOC: one field name a percolator value.
    format!("{field}.minimum_should_match_field")
}

/// Checks a stored query as `PercolatorFieldMapper.parse` does before it
/// indexes it: parsed and built against the index mapping. The node
/// implements it with the reader's query parser; the writer holds it.
pub trait PercolatorAnalyzer: Send + Sync {
    /// What `QueryAnalyzer` extracts from `query`, the JSON value of the
    /// percolator field `field` under `mapping`.
    ///
    /// # Errors
    ///
    /// The exception the Java's parse or build of the query throws.
    fn analyze(
        &self,
        mapping: &Mapping,
        field: &str,
        query: &str,
    ) -> Result<Extracted, MappingError>;
}

/// How a parse treats a percolator value.
#[derive(Clone, Copy, Default)]
pub enum PercolatorPolicy<'p> {
    /// Refused: a writer without a query parser cannot check the query.
    #[default]
    Refused,
    /// Indexed unchecked, as `failed`: a document the writer already
    /// accepted, as the reader's overlay and a replay without an analyzer
    /// read it.
    Trusted,
    /// A document the writer already accepted, analysed again: indexed with
    /// what the analyzer extracts, or as `failed` when it refuses.
    Replayed(&'p dyn PercolatorAnalyzer),
    /// Checked by the analyzer, then indexed with what it extracts.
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
        let trusted = matches!(
            self.percolator,
            PercolatorPolicy::Trusted | PercolatorPolicy::Replayed(_)
        );
        if !matches!(tok, Tok::BeginObject) && !trusted {
            return Err(MappingError::of_kind(
                "parsing_exception",
                "[_na] query malformed, must start with start_object",
            ));
        }
        // ALLOC: the query's value, bounded by the document's bytes.
        let query = self.reader.read_value(tok)?;
        let extracted = match self.percolator {
            PercolatorPolicy::Refused => {
                return Err(MappingError::unsupported(
                    "a [percolator] value on a node built without the reader's query parser",
                ));
            }
            PercolatorPolicy::Trusted => Extracted::Unknown,
            // ALLOC: the query's text, bounded by the document's bytes.
            PercolatorPolicy::Replayed(analyzer) => analyzer
                .analyze(self.mapping, full, &query.to_json())
                .unwrap_or_default(),
            // ALLOC: the query's text, bounded by the document's bytes.
            PercolatorPolicy::Checked(analyzer) => {
                analyzer.analyze(self.mapping, full, &query.to_json())?
            }
        };
        self.processed(full, field, extracted);
        Ok(())
    }

    /// `processQuery`: the fields `extracted` indexes under `full`, whose
    /// `extraction_result` sub-field is `field`.
    fn processed(&mut self, full: &str, field: String, extracted: Extracted) {
        let Extracted::Narrowed {
            terms,
            verified,
            match_all,
            msm,
        } = extracted
        else {
            // ALLOC: one field a percolator value, at most one a document.
            self.out
                .fields
                .push((field, FieldValue::Extraction(EXTRACTION_FAILED)));
            return;
        };
        let terms_field = extracted_terms_field(full);
        // ALLOC: one field a term, bounded by the query's bytes.
        self.out.fields.reserve(terms.len().saturating_add(4));
        for (f, bytes) in terms {
            // ALLOC: one term, bounded by the query's bytes.
            let mut term =
                Vec::with_capacity(f.len().saturating_add(bytes.len()).saturating_add(1));
            term.extend_from_slice(f.as_bytes());
            term.push(FIELD_VALUE_SEPARATOR);
            term.extend_from_slice(&bytes);
            self.out
                .fields
                .push((terms_field.clone(), FieldValue::ExtractedTerm(term)));
        }
        let results: &[&'static str] = match (match_all, verified) {
            (true, true) => &[EXTRACTION_FAILED, EXTRACTION_COMPLETE],
            (true, false) => &[EXTRACTION_FAILED],
            (false, true) => &[EXTRACTION_COMPLETE],
            (false, false) => &[EXTRACTION_PARTIAL],
        };
        for r in results {
            self.out
                .fields
                .push((field.clone(), FieldValue::Extraction(r)));
        }
        // `createFieldNamesField`: the percolator field's path.
        self.out
            .fields
            .push((full.to_owned(), FieldValue::FieldName));
        self.out.fields.push((
            minimum_should_match_field(full),
            FieldValue::ExtractionMinimum(msm),
        ));
    }
}
