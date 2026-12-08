//! The `terms` lookup: a `terms` query whose values are read from a field
//! of another document.
//!
//! Ported from `TermsLookup` (its `PARSER`), the lookup branch of
//! `TermsQueryBuilder.fromXContent`, `TermsQueryBuilder.fetch` for a
//! lookup by id, and `XContentMapValues.extractRawValues` over the source
//! its get filters to the path
//! (server/src/main/java/org/opensearch/indices/TermsLookup.java,
//! server/src/main/java/org/opensearch/index/query/TermsQueryBuilder.java,
//! server/src/main/java/org/opensearch/common/xcontent/support/XContentMapValues.java)
//! at OpenSearch 3.10.0.
//!
//! OpenSearch reads the document while the request is rewritten on the
//! coordinating node, after the whole body is parsed and before any shard
//! sees it. Here a body that holds a lookup is parsed twice: the first parse
//! notes each lookup and refuses a malformed body before any document is
//! read; the documents are then read, each distinct lookup once; the second
//! parse takes their values in the same order. Every shard runs a plain
//! `terms` query, and a lookup costs one document get a request.

use std::cell::RefCell;
use std::collections::VecDeque;

use crate::dsl::error::DslError;
use crate::dsl::queries::percolate::Indexed;
use crate::dsl::source::SearchSource;
use crate::dsl::tokens::{Host, Kind, ParseHost, Parser, Recorder};
use crate::dsl::values::{Value, suggest};
use crate::failure::Failure;

/// The most distinct lookups one request reads.
pub const MAX_LOOKUPS: usize = 1024;

/// The most bytes a looked-up document's recorded tokens may take.
pub const MAX_LOOKUP_RECORDED_BYTES: usize = 4 << 20;

/// The lookup parser's fields, for `SuggestingErrorOnUnknown`.
const DECLARED: [&str; 6] = ["index", "id", "path", "query", "routing", "store"];

/// One lookup by id: where the values are read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Spec {
    /// The index of the document.
    pub index: String,
    /// Its id.
    pub id: String,
    /// The field its values are read from, dotted.
    pub path: String,
    /// The routing its get takes.
    pub routing: Option<String>,
}

/// What a `terms_lookup` object parsed to.
#[derive(Debug)]
pub(crate) struct Parsed {
    spec: Spec,
    by_query: bool,
    store: bool,
}

/// The lookups of a parse: noted by the first, answered to the second.
#[derive(Debug, Default)]
pub struct Lookups {
    asked: Vec<Spec>,
    distinct: usize,
    answers: VecDeque<Vec<Value>>,
    pub(crate) answering: bool,
    /// The documents indexed `percolate` queries name, in parse order.
    indexed: Vec<Indexed>,
    /// Their sources, for the second parse.
    pub(crate) documents: VecDeque<String>,
}

impl Lookups {
    /// Notes an indexed `percolate` document, within [`MAX_LOOKUPS`] reads.
    pub(crate) fn note_indexed(&mut self, spec: Indexed) -> Result<(), DslError> {
        if self.indexed.len() >= MAX_LOOKUPS {
            // ALLOC: error path; one message.
            return Err(DslError::unsupported(&format!(
                "more than [{MAX_LOOKUPS}] indexed [percolate] documents in one request"
            )));
        }
        // ALLOC: one entry an indexed percolate, at most MAX_LOOKUPS.
        self.indexed.push(spec);
        Ok(())
    }
}

/// [`SearchSource::parse_hosted`]: parsed once, and when it holds lookups,
/// their documents read and parsed again with their values.
pub(crate) fn parse_hosted<'r>(
    rec: &'r Recorder,
    host: &'r RefCell<dyn ParseHost + 'r>,
    query_only: bool,
) -> Result<SearchSource, DslError> {
    let lookups = RefCell::new(Lookups::default());
    let hosted = || Host {
        host,
        lookups: &lookups,
    };
    let first = SearchSource::parse_from(rec, rec.parser_hosted(hosted()), query_only)?;
    let asked = std::mem::take(&mut lookups.borrow_mut().asked);
    let indexed = std::mem::take(&mut lookups.borrow_mut().indexed);
    if asked.is_empty() && indexed.is_empty() {
        return Ok(first);
    }
    drop(first);
    // ALLOC: one entry a lookup, at most MAX_LOOKUPS.
    let mut answers: VecDeque<Vec<Value>> = VecDeque::with_capacity(asked.len());
    for (i, spec) in asked.iter().enumerate() {
        let earlier = asked.iter().take(i).position(|s| s == spec);
        let values = match earlier.and_then(|at| answers.get(at)) {
            Some(same) => {
                host.borrow_mut().reserve(footprint(same))?;
                // ALLOC: a copy of an earlier answer, charged above.
                same.clone()
            }
            None => fetch(host, spec)?,
        };
        answers.push_back(values);
    }
    // ALLOC: one entry an indexed percolate, at most MAX_LOOKUPS.
    let mut documents: VecDeque<String> = VecDeque::with_capacity(indexed.len());
    for (i, spec) in indexed.iter().enumerate() {
        // The same document is read once; its copy is charged.
        let earlier = indexed.iter().take(i).position(|s| s == spec);
        let document = match earlier.and_then(|at| documents.get(at)) {
            Some(same) => {
                host.borrow_mut().reserve(same.len())?;
                // ALLOC: a copy of an earlier document, charged above.
                same.clone()
            }
            None => crate::dsl::queries::percolate::fetch(host, spec)?,
        };
        documents.push_back(document);
    }
    {
        let mut l = lookups.borrow_mut();
        l.answers = answers;
        l.documents = documents;
        l.answering = true;
    }
    let second = SearchSource::parse_from(rec, rec.parser_hosted(hosted()), query_only);
    // The second parse walks the same tokens, so it takes every answer.
    debug_assert!(
        second.is_err()
            || (lookups.borrow().answers.is_empty() && lookups.borrow().documents.is_empty())
    );
    second
}

/// `TermsLookup.PARSER`: on the lookup object's start, ends on its end.
pub(crate) fn parse(p: &mut Parser<'_>) -> Result<Parsed, DslError> {
    let (mut index, mut id, mut path) = (None, None, None);
    let (mut query, mut routing, mut store) = (false, None, false);
    // `ConstructingObjectParser` builds once its four arguments are set,
    // counting a repeat as another.
    let (mut collected, mut built) = (0usize, false);
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {}
            Some(_) => continue,
        }
        let name = p.text();
        let at = p.location();
        if !DECLARED.contains(&name) {
            return Err(DslError::xcontent(
                at,
                // ALLOC: error path; one message.
                &format!(
                    "[terms_lookup] unknown field [{name}]{}",
                    suggest(name, &DECLARED)
                ),
                None,
            ));
        }
        let kind = p.next_token();
        let wanted = match name {
            "query" => Kind::StartObject,
            "store" if kind == Some(Kind::Bool) => Kind::Bool,
            _ => Kind::String,
        };
        if kind != Some(wanted) {
            return Err(DslError::xcontent(
                p.location(),
                // ALLOC: error path; one message.
                &format!(
                    "[terms_lookup] {name} doesn't support values of type: {}",
                    kind.map_or("null", Kind::name)
                ),
                None,
            ));
        }
        match name {
            "routing" => routing = Some(owned(p.text())),
            "store" => store = boolean(p)?,
            _ => {
                match name {
                    "index" => index = Some(owned(p.text())),
                    "id" => id = Some(owned(p.text())),
                    "path" => path = Some(owned(p.text())),
                    _ => {
                        p.skip_children();
                        query = true;
                    }
                }
                collected = collected.saturating_add(1);
                if collected == 4 && !built {
                    check_id_or_query(id.is_some(), query)?;
                    built = true;
                }
            }
        }
    }
    if !built {
        let missing: Vec<&str> = [("index", index.is_none()), ("path", path.is_none())]
            .iter()
            .filter(|(_, m)| *m)
            .map(|(n, _)| *n)
            // ALLOC: error path; at most two names.
            .collect();
        if !missing.is_empty() {
            return Err(DslError::illegal(
                // ALLOC: error path; one message.
                format!("Required [{}]", missing.join(", ")),
            ));
        }
        check_id_or_query(id.is_some(), query)?;
    }
    // Built from a repeated argument, what is missing stays empty.
    Ok(Parsed {
        spec: Spec {
            index: index.unwrap_or_default(),
            id: id.unwrap_or_default(),
            path: path.unwrap_or_default(),
            routing,
        },
        by_query: query,
        store,
    })
}

fn owned(s: &str) -> String {
    // ALLOC: one lookup field, bounded by the body's recording.
    s.to_owned()
}

/// `parser.booleanValue()` on a boolean or the text `true` or `false`.
fn boolean(p: &Parser<'_>) -> Result<bool, DslError> {
    match p.text() {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(DslError::xcontent(
            p.location(),
            "[terms_lookup] failed to parse field [store]",
            Some(DslError::illegal(
                // ALLOC: error path; one message.
                format!("Failed to parse value [{other}] as only [true] or [false] are allowed."),
            )),
        )),
    }
}

/// The `TermsLookup` constructor's check, as `buildTarget` wraps it.
fn check_id_or_query(id: bool, query: bool) -> Result<(), DslError> {
    let reason = match (id, query) {
        (false, false) => {
            "[terms] query lookup element requires specifying either the id or the query."
        }
        (true, true) => "[terms] query lookup element cannot specify both id and query.",
        _ => return Ok(()),
    };
    Err(DslError::Failure(
        Failure::plain(
            "x_content_parse_exception",
            "Failed to build [terms_lookup] after last required field arrived",
        )
        .caused_by(DslError::illegal(reason).into_failure()),
    ))
}

/// The values of the `terms` query `parsed` names: none on the first
/// parse, which notes the lookup, and its document's on the second.
pub(crate) fn values(p: &Parser<'_>, parsed: Parsed) -> Result<Vec<Value>, DslError> {
    if parsed.by_query {
        return Err(DslError::unsupported("the [terms] lookup by [query]"));
    }
    if parsed.store {
        return Err(DslError::unsupported(
            "the [terms] lookup with [store] true",
        ));
    }
    let Some(host) = p.host() else {
        return Err(DslError::unsupported("the [terms] lookup"));
    };
    let mut lookups = host.lookups.borrow_mut();
    if lookups.answering {
        return lookups
            .answers
            .pop_front()
            .ok_or_else(|| DslError::illegal("a [terms] lookup was not read"));
    }
    if !lookups.asked.contains(&parsed.spec) {
        if lookups.distinct >= MAX_LOOKUPS {
            // ALLOC: error path; one message.
            return Err(DslError::unsupported(&format!(
                "more than [{MAX_LOOKUPS}] distinct [terms] lookups in one request"
            )));
        }
        lookups.distinct = lookups.distinct.saturating_add(1);
    }
    // ALLOC: one entry a lookup, at most MAX_LOOKUPS.
    lookups.asked.push(parsed.spec);
    // ALLOC: none; an empty list.
    Ok(Vec::new())
}

/// What `values` holds, as charged while the request holds it.
fn footprint(values: &[Value]) -> usize {
    values.iter().fold(
        values.len().saturating_mul(std::mem::size_of::<Value>()),
        |n, v| n.saturating_add(v.text().len()),
    )
}

/// `fetch` by id: the document's values at the lookup's path, none when
/// there is no such document or it has no source. The source and its
/// recording are charged while the values are read; the values while the
/// request holds them.
fn fetch(host: &RefCell<dyn ParseHost + '_>, spec: &Spec) -> Result<Vec<Value>, DslError> {
    let source = host
        .borrow_mut()
        .fetch_source(&spec.index, &spec.id, spec.routing.as_deref())?;
    let Some(source) = source.filter(|s| !s.is_empty()) else {
        // ALLOC: none; an empty list.
        return Ok(Vec::new());
    };
    let rec = Recorder::new(MAX_LOOKUP_RECORDED_BYTES);
    let charge = source.len().saturating_add(rec.bytes_after(source.len()));
    host.borrow_mut().reserve(charge)?;
    let read = values_at(&source, &spec.path, rec);
    host.borrow_mut().release(charge);
    let values = read?;
    host.borrow_mut().reserve(footprint(&values))?;
    Ok(values)
}

#[path = "terms_lookup_values.rs"]
mod extract;
#[cfg(test)]
use extract::elements;
use extract::values_at;

#[cfg(test)]
#[path = "terms_lookup_tests.rs"]
mod tests;
