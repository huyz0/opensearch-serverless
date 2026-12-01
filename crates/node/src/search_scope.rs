//! Document-level and field-level security on a search: the query a role's
//! `dls` puts on a read is ANDed onto the request's own, the fields its `fls`
//! hides are dropped from the hits' source, and a request that could still
//! reveal one is refused
//! ([ADR 0095](../../../docs/adr/0095-document-level-security-filters-at-the-route-fail-closed.md),
//! [ADR 0097](../../../docs/adr/0097-field-level-security-by-exclude-list-hides-source-and-refuses-references.md)).

use oss_blob::BlobStore;
use oss_reader::dsl::tokens::Kind;
use oss_reader::dsl::{BoolQuery, Query, Recorder, SearchSource, source};
use oss_rest::{Request, RestError};

use super::{Answer, SearchService, bad_request};

/// What a request's reads carry for the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadView {
    /// The query (a JSON object) the reads must also match.
    pub query: Option<String>,
    /// The fields the reads must not return or mention, sorted.
    pub hidden: Vec<String>,
}

/// Where a request's security view comes from.
pub trait ReadScope: Send + Sync {
    /// The view the request's reads carry; `None` when none applies. A
    /// refusal when the caller may not read what the request names, or when
    /// the view cannot be made safely.
    fn scope(&self, req: &Request<'_>) -> Result<Option<ReadView>, RestError>;
}

/// The keys that return field values by a route other than `_source`.
const RETURNING: [&str; 7] = [
    "fields",
    "docvalue_fields",
    "stored_fields",
    "script_fields",
    "script",
    "runtime_mappings",
    "highlight",
];

/// The URL parameters that carry field names.
const FIELD_PARAMS: [&str; 8] = [
    "q",
    "df",
    "sort",
    "_source",
    "_source_includes",
    "_source_excludes",
    "docvalue_fields",
    "stored_fields",
];

fn refused() -> Answer {
    Answer::Rest(RestError::simple(
        403,
        "no permissions for [indices:data/read/search] with the field-level security applied",
    ))
}

/// Whether `pattern` (`*` any run, `?` one character) matches all of `text`.
// ARITH: indices into the two slices, each stepped by one and bounded by their lengths.
#[allow(clippy::arithmetic_side_effects)]
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|n| glob(rest, &text[n..])),
        Some((b'?', rest)) => !text.is_empty() && glob(rest, &text[1..]),
        Some((c, rest)) => text.first() == Some(c) && glob(rest, &text[1..]),
    }
}

impl ReadView {
    /// Whether `name` is a hidden field, a parent path of one or a child path
    /// of one, or a wildcard that could stand for any of those.
    fn names(&self, name: &str) -> bool {
        let wild = name.contains(['*', '?']);
        self.hidden.iter().any(|h| {
            name == h
                || name
                    .strip_prefix(h.as_str())
                    .is_some_and(|r| r.starts_with('.'))
                || h.strip_prefix(name).is_some_and(|r| r.starts_with('.'))
                || (wild
                    && (glob(name.as_bytes(), h.as_bytes())
                        || glob(name.as_bytes(), format!("{h}.x").as_bytes())))
        })
    }

    /// Whether `text` mentions a hidden field's name anywhere in it.
    fn mentions(&self, text: &str) -> bool {
        self.hidden.iter().any(|h| text.contains(h.as_str()))
    }

    /// Refuses a request that names a hidden field, or asks for a value by a
    /// route that does not go through `_source`: any key or string of the
    /// body, and the URL parameters that carry fields.
    pub(super) fn check(&self, rec: &Recorder, req: &Request<'_>) -> Result<(), Answer> {
        if self.hidden.is_empty() {
            return Ok(());
        }
        for name in FIELD_PARAMS {
            if let Some(value) = req.param(name)
                && (self.names(&value) || self.mentions(&value))
            {
                return Err(refused());
            }
        }
        let mut parser = rec.parser();
        while let Some(kind) = parser.next_token() {
            let bad = match kind {
                Kind::FieldName => {
                    let key = parser.text();
                    RETURNING.contains(&key) || self.names(key)
                }
                Kind::String => {
                    let value = parser.text();
                    self.names(value)
                        || (parser.current_name() == Some("query") && self.mentions(value))
                }
                _ => false,
            };
            if bad {
                return Err(refused());
            }
        }
        Ok(())
    }
}

/// `source` narrowed to `view`: its query ANDed with the view's, and the
/// hidden fields excluded from the hits' source. The request's own query keeps
/// its scoring; without one the filter narrows a match-all.
pub(super) fn narrow(source: &mut SearchSource, view: Option<&ReadView>) -> Result<(), Answer> {
    let Some(view) = view else {
        return Ok(());
    };
    for field in &view.hidden {
        source.source.excludes.push(field.clone());
        source.source.excludes.push(format!("{field}.*"));
    }
    let Some(filter) = &view.query else {
        return Ok(());
    };
    // ALLOC: one request's filter, at most the filter bound.
    let mut text = Vec::with_capacity(filter.len().saturating_add(10));
    text.extend_from_slice(br#"{"query":"#);
    text.extend_from_slice(filter.as_bytes());
    text.push(b'}');
    let mut rec = Recorder::new(oss_reader::dsl::MAX_RECORDED_BYTES);
    let mut tokenizer = source::tokenizer();
    tokenizer.feed(&text, &mut rec).map_err(bad_request)?;
    tokenizer.finish(&mut rec).map_err(bad_request)?;
    let scoped = SearchSource::parse(&rec).map_err(bad_request)?;
    let Some(filter) = scoped.query else {
        return Err(Answer::Rest(RestError::simple(
            403,
            "the document-level security query is empty",
        )));
    };
    let own = source
        .query
        .take()
        .unwrap_or(Query::MatchAll { boost: 1.0 });
    source.query = Some(Query::Bool(Box::new(BoolQuery {
        must: vec![own],
        filter: vec![filter],
        adjust_pure_negative: true,
        boost: 1.0,
        ..BoolQuery::default()
    })));
    Ok(())
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// Installs where a request's security view comes from. False when one
    /// is installed already.
    pub fn set_read_scope(&self, scope: std::sync::Arc<dyn ReadScope>) -> bool {
        self.scope.set(scope).is_ok()
    }

    /// The view the request's reads carry, when a scope is installed.
    pub(super) fn security_view(&self, req: &Request<'_>) -> Result<Option<ReadView>, Answer> {
        match self.scope.get() {
            Some(scope) => scope.scope(req).map_err(Answer::Rest),
            None => Ok(None),
        }
    }
}
