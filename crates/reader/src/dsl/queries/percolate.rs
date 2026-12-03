//! `percolate`: the stored queries of a `percolator` field that match the
//! given documents.
//!
//! Ported from `PercolateQueryBuilder`'s parser and `doToQuery`
//! (modules/percolator/src/main/java/org/opensearch/percolator/PercolateQueryBuilder.java)
//! at OpenSearch 3.10.0. The matches are found before the query tree is
//! built (`crate::percolate`), and the built query is their fixed set.

use oss_doc::mapping::json::write_str;

use super::More;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{float_value, name_value};
use crate::failure::Failure;
use crate::lucene_query::unsupported;

/// How deep a given document may nest.
const MAX_DOCUMENT_DEPTH: usize = 128;

/// A parsed `percolate` query.
#[derive(Clone, Debug, PartialEq)]
pub struct Percolate {
    /// `field`: the percolator field.
    pub field: String,
    /// `document`, or each of `documents`, as JSON.
    pub documents: Vec<String>,
    /// `name`: what `_percolator_document_slot` is named by.
    pub name: Option<String>,
    /// The boost.
    pub boost: f32,
}

/// `[percolate] <reason>`, as `ObjectParser` throws it.
fn xcontent(p: &Parser<'_>, reason: &str) -> DslError {
    // ALLOC: error path; one message.
    DslError::xcontent(p.location(), &format!("[percolate] {reason}"), None)
}

/// A value of the wrong kind for `key`.
fn wrong(p: &Parser<'_>, key: &str) -> DslError {
    let kind = p.current_token().map_or("null", Kind::name);
    // ALLOC: error path; one message.
    xcontent(p, &format!("{key} doesn't support values of type: {kind}"))
}

/// The object or value `p` is on, written to `out` as JSON; ends on its last
/// token.
fn copy(p: &mut Parser<'_>, out: &mut String, depth: usize) -> Result<(), DslError> {
    if depth > MAX_DOCUMENT_DEPTH {
        return Err(xcontent(p, "document nests too deep"));
    }
    match p.current_token() {
        Some(Kind::StartObject) => {
            out.push('{');
            let mut first = true;
            while p.next_token() == Some(Kind::FieldName) {
                if !first {
                    out.push(',');
                }
                first = false;
                write_str(out, p.text());
                out.push(':');
                p.next_token();
                copy(p, out, depth.saturating_add(1))?;
            }
            out.push('}');
        }
        Some(Kind::StartArray) => {
            out.push('[');
            let mut first = true;
            while !matches!(p.next_token(), Some(Kind::EndArray) | None) {
                if !first {
                    out.push(',');
                }
                first = false;
                copy(p, out, depth.saturating_add(1))?;
            }
            out.push(']');
        }
        Some(Kind::String) => write_str(out, p.text()),
        Some(Kind::Number | Kind::Bool) => out.push_str(p.text()),
        _ => out.push_str("null"),
    }
    Ok(())
}

/// One document: an object, copied whole.
fn document(p: &mut Parser<'_>, key: &str) -> Result<String, DslError> {
    if p.current_token() != Some(Kind::StartObject) {
        return Err(wrong(p, key));
    }
    // ALLOC: one document's text, bounded by the body's recording.
    let mut out = String::new();
    copy(p, &mut out, 0)?;
    Ok(out)
}

/// `fromXContent`: on the query object's start, ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let mut field = None;
    let mut one = None;
    let mut many: Option<Vec<String>> = None;
    let mut indexed = false;
    let mut name = None;
    let mut boost = 1.0;
    let mut key = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => key = p.text(),
            Some(_) => match key {
                "field" | "name" => {
                    if p.current_token() != Some(Kind::String) {
                        return Err(wrong(p, key));
                    }
                    // ALLOC: one string a query.
                    let text = Some(p.text().to_owned());
                    if key == "field" {
                        field = text;
                    } else {
                        name = text;
                    }
                }
                "document" => one = Some(document(p, key)?),
                // `declareObjectArray`: an array of objects, or one object
                // as `ObjectParser.parseArray` takes it.
                "documents" if p.current_token() == Some(Kind::StartObject) => {
                    // ALLOC: one given document, bounded by the body's recording.
                    many = Some(vec![document(p, key)?]);
                }
                "documents" => {
                    if p.current_token() != Some(Kind::StartArray) {
                        return Err(wrong(p, key));
                    }
                    // ALLOC: one entry a given document, bounded by the body's recording.
                    let mut docs = Vec::new();
                    while !matches!(p.next_token(), Some(Kind::EndArray) | None) {
                        docs.push(document(p, key)?);
                    }
                    many = Some(docs);
                }
                // `declareString`, and `declareLong` for the version.
                "index" | "id" | "routing" | "preference" | "version" => {
                    let number = key == "version" && p.current_token() == Some(Kind::Number);
                    if p.current_token() != Some(Kind::String) && !number {
                        return Err(wrong(p, key));
                    }
                    indexed |= key == "id";
                }
                "boost" => boost = float_value(p)?,
                "_name" => name_value(p)?,
                // ALLOC: error path; one message.
                _ => return Err(xcontent(p, &format!("unknown field [{key}]"))),
            },
        }
    }
    // `declareExclusiveFieldSet` and `declareRequiredFieldSet`, then the
    // constructor's required `field`.
    let given: Vec<&str> = [
        ("document", one.is_some()),
        ("documents", many.is_some()),
        ("id", indexed),
    ]
    .into_iter()
    .filter_map(|(k, set)| set.then_some(k))
    // ALLOC: at most three names.
    .collect();
    if given.len() > 1 {
        // ALLOC: error path; one message.
        return Err(DslError::illegal(format!(
            "The following fields are not allowed together: [{}] ",
            given.join(", ")
        )));
    }
    if given.is_empty() {
        return Err(DslError::illegal(
            "Required one of fields [document, documents, id], but none were specified. ",
        ));
    }
    let Some(field) = field else {
        return Err(DslError::illegal("Required [field]"));
    };
    if indexed {
        return Err(DslError::Failure(unsupported(
            "percolating an indexed document ([index] and [id])",
        )));
    }
    let documents = match (one, many) {
        // ALLOC: one entry.
        (Some(d), _) => vec![d],
        (None, Some(docs)) => docs,
        (None, None) => unreachable!("one of them is given"),
    };
    // ALLOC: one box a percolate query.
    Ok(More::Percolate(Box::new(Percolate {
        field,
        documents,
        name,
        boost,
    })))
}

/// The refusal of a `percolate` query on a path that does not find its
/// matches before building the tree.
pub fn not_run() -> Failure {
    unsupported("a [percolate] query here")
}

#[cfg(test)]
#[path = "percolate_tests.rs"]
mod tests;
