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
    let mut spec = Indexed::default();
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
                    // ALLOC: one string a field, bounded by the body's recording.
                    let text = p.text().to_owned();
                    match key {
                        "index" => spec.index = Some(text),
                        "id" => spec.id = text,
                        "routing" => spec.routing = Some(text),
                        "version" => spec.version = Some(long(p)?),
                        // `preference` picks a copy; every read here is the
                        // owner's, so it changes nothing.
                        _ => {}
                    }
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
    let documents = match (one, many) {
        // ALLOC: one entry.
        (Some(d), _) => vec![d],
        (None, Some(docs)) => docs,
        (None, None) => indexed_document(p, spec)?,
    };
    // ALLOC: one box a percolate query.
    Ok(More::Percolate(Box::new(Percolate {
        field,
        documents,
        name,
        boost,
    })))
}

/// `declareLong`: a number, or text that parses as one.
fn long(p: &Parser<'_>) -> Result<i64, DslError> {
    p.text().parse().map_err(|_| {
        // ALLOC: error path; one message.
        xcontent(p, "failed to parse field [version]")
    })
}

/// The document an indexed percolate names: none on the first parse, which
/// notes it, and its source on the second (`doRewrite`'s get).
fn indexed_document(p: &Parser<'_>, spec: Indexed) -> Result<Vec<String>, DslError> {
    if spec.index.is_none() {
        // The constructor's check, as `ConstructingObjectParser` wraps it.
        return Err(DslError::Failure(
            Failure::plain(
                "x_content_parse_exception",
                "Failed to build [percolate] after last required field arrived",
            )
            .caused_by(DslError::illegal("[index] is a required argument").into_failure()),
        ));
    }
    let Some(host) = p.host() else {
        return Err(DslError::Failure(unsupported(
            "percolating an indexed document ([index] and [id])",
        )));
    };
    let mut lookups = host.lookups.borrow_mut();
    if lookups.answering {
        let document = lookups
            .documents
            .pop_front()
            .ok_or_else(|| DslError::illegal("an indexed [percolate] document was not read"))?;
        // ALLOC: one entry.
        return Ok(vec![document]);
    }
    lookups.note_indexed(spec)?;
    // ALLOC: none; an empty list, for the second parse to fill.
    Ok(Vec::new())
}

/// The document an indexed percolate reads: `index`, `id`, `routing` and
/// `version`; `preference` is read and changes nothing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Indexed {
    /// `index`.
    pub index: Option<String>,
    /// `id`.
    pub id: String,
    /// `routing`.
    pub routing: Option<String>,
    /// `version`: the version the document must have.
    pub version: Option<i64>,
}

/// Reads `spec`'s document as `doRewrite` does: refused when it is missing,
/// at another version, or has no source; its source charged while the
/// request holds it.
pub(crate) fn fetch(
    host: &std::cell::RefCell<dyn crate::dsl::tokens::ParseHost + '_>,
    spec: &Indexed,
) -> Result<String, DslError> {
    let index = spec.index.as_deref().unwrap_or_default();
    let id = spec.id.as_str();
    if let Some(failure) = invalid(spec) {
        return Err(host.borrow_mut().refuse(400, failure));
    }
    // `Versions.MATCH_ANY` asks for no particular version.
    let wanted = spec.version.filter(|v| *v != MATCH_ANY);
    let got = host
        .borrow_mut()
        .fetch_document(index, id, spec.routing.as_deref())?;
    let Some((source, version)) = got else {
        return Err(host.borrow_mut().refuse(
            404,
            Failure::opensearch(
                "resource_not_found_exception",
                // ALLOC: error path; one message.
                format!("indexed document [{index}/{id}] couldn't be found"),
            ),
        ));
    };
    if let Some(wanted) = wanted.filter(|v| *v != version) {
        return Err(host.borrow_mut().refuse(
            409,
            Failure::opensearch(
                "version_conflict_engine_exception",
                // ALLOC: error path; one message.
                format!(
                    "[{id}]: version conflict, current version [{version}] is different than the one provided [{wanted}]"
                ),
            ),
        ));
    }
    if source.is_empty() {
        return Err(host.borrow_mut().refuse(
            400,
            Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!("indexed document [{index}/{id}] source disabled"),
            ),
        ));
    }
    host.borrow_mut().reserve(source.len())?;
    String::from_utf8(source).map_err(|_| DslError::illegal("the indexed document is not UTF-8"))
}

/// `Versions.MATCH_ANY`.
const MATCH_ANY: i64 = -3;

/// `GetRequest.validate` for the get `doRewrite` sends: an empty id, and a
/// version `VersionType.INTERNAL` does not read (`> 0` or `MATCH_ANY`).
fn invalid(spec: &Indexed) -> Option<Failure> {
    // ALLOC: error path; at most two messages.
    let mut errors = Vec::new();
    if spec.id.is_empty() {
        errors.push("id is missing".to_owned());
    }
    if let Some(v) = spec.version.filter(|v| *v <= 0 && *v != MATCH_ANY) {
        // ALLOC: error path; one message.
        errors.push(format!(
            "illegal version value [{v}] for version type [INTERNAL]"
        ));
    }
    if errors.is_empty() {
        return None;
    }
    // ALLOC: error path; one message.
    let mut reason = "Validation Failed: ".to_owned();
    for (n, e) in errors.iter().enumerate() {
        reason.push_str(&format!("{}: {e};", n.saturating_add(1)));
    }
    Some(Failure::plain(
        "action_request_validation_exception",
        reason,
    ))
}

/// The refusal of a `percolate` query on a path that does not find its
/// matches before building the tree.
pub fn not_run() -> Failure {
    unsupported("a [percolate] query here")
}

#[cfg(test)]
#[path = "percolate_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "percolate_indexed_tests.rs"]
mod indexed_tests;
