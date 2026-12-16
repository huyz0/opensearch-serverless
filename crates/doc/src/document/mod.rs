//! A document read against a mapping, as OpenSearch's `DocumentParser`
//! reads one: the values each mapped field indexes, the fields left in
//! `_ignored`, and the mapping update dynamic mapping makes, with the
//! Java's refusals and messages.
//!
//! The document is pulled token by token from its bytes; nothing but the
//! values and the update is built from it.

mod constant;
mod copy;
mod dynamic;
mod feature;
mod field_value;
pub mod geo;
mod join;
mod lookup;
mod nested;
mod percolator;
mod preview;
mod reader;
mod shape;
mod values;
mod vector;
mod walk;

pub use percolator::{
    EXTRACTION_COMPLETE, EXTRACTION_FAILED, EXTRACTION_PARTIAL, Extracted, FIELD_VALUE_SEPARATOR,
    PercolatorAnalyzer, PercolatorPolicy, extracted_terms_field, extraction_result_field,
    minimum_should_match_field,
};
pub(crate) use preview::hash_order;
pub use values::{FieldValue, parse_date};

use crate::mapping::{Limits, Mapping, MappingError, Object};

/// A nested object read as a document of its own.
#[derive(Clone, Debug, PartialEq)]
pub struct NestedDocument {
    /// The nested object's full path, as `_nested_path` holds it.
    pub path: String,
    /// Each value its fields index, by full name, in document order.
    pub fields: Vec<(String, FieldValue)>,
}

/// What a document gives its index.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParsedDocument {
    /// Each value a field indexes, by the field's full name, in document
    /// order; a multi-field follows its parent's value.
    pub fields: Vec<(String, FieldValue)>,
    /// The nested objects as documents, in the order they complete: an
    /// object's own nested objects before it, and the document after them
    /// all, as Lucene's block join wants its children.
    pub nested: Vec<NestedDocument>,
    /// Fields that kept a malformed value out of the index
    /// (`ignore_malformed`), for `_ignored`, once each, in the order first
    /// met. A keyword
    /// over its `ignore_above` is dropped without being listed, as
    /// `KeywordFieldMapper` drops it.
    pub ignored: Vec<String>,
    /// The fields and objects dynamic mapping added, as a mapping of their
    /// own, or `None` when it added none.
    pub update: Option<Mapping>,
    /// The index's mapping with `update` merged in, when there is one.
    pub grown: Option<Mapping>,
}

/// Reads `source`, the document with id `id`, against `mapping`.
///
/// # Errors
///
/// The [`MappingError`] OpenSearch answers the index request with: a
/// value a field cannot read, a field `dynamic: strict` refuses, a bad
/// field name, malformed JSON (`mapper_parsing_exception` with the cause),
/// or a dynamic field whose values disagree on its type
/// (`illegal_argument_exception`).
///
/// A percolator value is indexed unchecked: this is the parse of a document
/// the writer already accepted.
pub fn parse(mapping: &Mapping, id: &str, source: &[u8]) -> Result<ParsedDocument, MappingError> {
    parse_replayed_with_knn(mapping, id, source, true)
}

/// Reads an accepted document using the index's vector mode.
///
/// # Errors
///
/// As [`parse`].
pub fn parse_replayed_with_knn(
    mapping: &Mapping,
    id: &str,
    source: &[u8],
    index_knn: bool,
) -> Result<ParsedDocument, MappingError> {
    let mut parser = walk::Parser::new(mapping, id, source);
    parser.percolator = PercolatorPolicy::Trusted;
    parse_with(parser, mapping, index_knn)
}

/// As [`parse_replayed_with_knn`], for a caller that does not know the
/// index's mapping limits (the reader's overlay): the writer admitted this
/// document under them, so none is checked.
///
/// # Errors
///
/// As [`parse`], except a limit.
pub fn parse_admitted_with_knn(
    mapping: &Mapping,
    id: &str,
    source: &[u8],
    index_knn: bool,
) -> Result<ParsedDocument, MappingError> {
    let mut parser = walk::Parser::new(mapping, id, source);
    parser.percolator = PercolatorPolicy::Trusted;
    parser.limits = Limits::UNBOUNDED;
    parse_with(parser, mapping, index_knn)
}

/// As [`parse`], for a document written with `routing`, which a child of a
/// `join` field must have: the writer's parse. The reader's overlay reads
/// documents the writer accepted with [`parse`].
///
/// # Errors
///
/// As [`parse`], and `[routing] is missing for join field [...]`. A
/// percolator value is refused: [`parse_checked`] checks one.
pub fn parse_routed(
    mapping: &Mapping,
    id: &str,
    routing: Option<&str>,
    source: &[u8],
) -> Result<ParsedDocument, MappingError> {
    parse_checked(mapping, id, routing, source, PercolatorPolicy::Refused)
}

/// As [`parse_routed`], with a percolator value treated as `percolator`
/// says.
///
/// # Errors
///
/// As [`parse_routed`], and the analyzer's refusal of a stored query.
pub fn parse_checked(
    mapping: &Mapping,
    id: &str,
    routing: Option<&str>,
    source: &[u8],
    percolator: PercolatorPolicy<'_>,
) -> Result<ParsedDocument, MappingError> {
    parse_checked_with_knn(mapping, id, routing, source, percolator, true)
}

/// As [`parse_checked`], applying the index's vector mode to dynamic fields.
///
/// # Errors
///
/// As [`parse_checked`], and an unsupported vector method on an index
/// with ANN disabled.
pub fn parse_checked_with_knn(
    mapping: &Mapping,
    id: &str,
    routing: Option<&str>,
    source: &[u8],
    percolator: PercolatorPolicy<'_>,
    index_knn: bool,
) -> Result<ParsedDocument, MappingError> {
    let mut parser = walk::Parser::new(mapping, id, source);
    // `IndexRequest.routing("")` keeps no routing.
    parser.routed = Some(routing.is_some_and(|r| !r.is_empty()));
    parser.percolator = percolator;
    parse_with(parser, mapping, index_knn)
}

fn parse_with(
    mut parser: walk::Parser<'_, '_>,
    mapping: &Mapping,
    index_knn: bool,
) -> Result<ParsedDocument, MappingError> {
    let limits = parser.limits;
    parser.document().map_err(wrap)?;
    let (mut doc, update, conflict) = parser.finish();
    if let Some(e) = conflict {
        return Err(e);
    }
    // A constant keyword is every document's, whether its source names it or not.
    for (name, value) in mapping.constants() {
        // ALLOC: one entry a constant field of the mapping.
        doc.fields.push((name, FieldValue::Keyword(value)));
    }
    if !update.children().is_empty() {
        let mut delta = Mapping::default();
        *delta.root_mut() = update;
        if !index_knn {
            crate::mapping::knn_exact::apply(delta.root_mut(), Some(mapping.root()))?;
        }
        doc.grown = Some(mapping.merge_with(&delta, limits)?);
        doc.update = Some(delta);
    }
    Ok(doc)
}

/// `wrapInMapperParsingException`: a mapper parsing error as it is, any
/// other as the cause of `failed to parse`.
fn wrap(e: MappingError) -> MappingError {
    if matches!(
        e.ty,
        "mapper_parsing_exception" | "strict_dynamic_mapping_exception"
    ) {
        e
    } else {
        MappingError::mapper_parsing("failed to parse").caused_by(e)
    }
}

/// Splits a field name on dots as `splitAndValidatePath` does, with
/// `String.split`'s dropping of trailing empty parts.
fn split_path(name: &str) -> Result<Vec<&str>, MappingError> {
    if !name.contains('.') {
        if name.is_empty() {
            return Err(MappingError::illegal_argument(
                "field name cannot be an empty string",
            ));
        }
        // ALLOC: one part; parse path.
        return Ok(vec![name]);
    }
    // ALLOC: one entry a part, bounded by the name's length.
    let mut parts: Vec<&str> = name.split('.').collect();
    while parts.last().is_some_and(|p| p.is_empty()) {
        parts.pop();
    }
    if parts.is_empty() {
        return Err(MappingError::illegal_argument(
            "field name cannot contain only the character [.]",
        ));
    }
    for part in &parts {
        if part.chars().all(char::is_whitespace) {
            return Err(if part.is_empty() {
                // ALLOC: document parse or error path; bounded by the document's bytes (the HTTP body bound).
                MappingError::illegal_argument(&format!(
                    "object field starting or ending with a [.] makes object resolution ambiguous: [{name}]"
                ))
            } else {
                // ALLOC: document parse or error path; bounded by the document's bytes (the HTTP body bound).
                MappingError::illegal_argument(&format!(
                    "object field cannot contain only whitespace: ['{name}']"
                ))
            });
        }
    }
    Ok(parts)
}

/// An empty object, as dynamic mapping adds one.
fn dynamic_object() -> Object {
    Object::new()
}
