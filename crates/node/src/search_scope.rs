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
    /// The fields the reads return as a digest, sorted.
    pub masked: Vec<String>,
    /// The salt the digests are keyed with.
    pub salt: std::sync::Arc<str>,
}

/// Where a request's security view comes from.
pub trait ReadScope: Send + Sync {
    /// The view the request's reads carry; `None` when none applies. A
    /// refusal when the caller may not read what the request names, or when
    /// the view cannot be made safely. `action` is the exact action the route
    /// authorizes; restrictions from another action must not replace it.
    fn scope(&self, req: &Request<'_>, action: &'static str)
    -> Result<Option<ReadView>, RestError>;

    /// Whether the request names one plain index the caller has no grant on by
    /// that name, which the route let through to be resolved: it may be an
    /// alias onto an index the caller may read. The service then answers one
    /// 403 for anything but one resolved index the caller is checked against.
    fn deferred(&self, _req: &Request<'_>, _action: &'static str) -> bool {
        false
    }

    /// The refusal for a request whose single name could not be resolved to
    /// indices the caller may read: the route's own denial, so nothing tells a
    /// missing name from a forbidden one.
    fn denied(&self, _req: &Request<'_>, action: &'static str) -> RestError {
        RestError::simple(
            403,
            format!("no permissions for [{action}] with the document-level security applied"),
        )
    }

    /// The names a `_search` or `_count` over a list may keep when the
    /// configuration drops forbidden names (`do_not_fail_on_forbidden`):
    /// `Some(list)` to read instead of the request's own, `None` to leave it.
    /// A refusal when none of the names may be read.
    fn kept_names(
        &self,
        _req: &Request<'_>,
        _action: &'static str,
    ) -> Result<Option<String>, RestError> {
        Ok(None)
    }

    /// The scope of a request's items, each naming its own indices: one
    /// policy snapshot and one identity check, taken once for the request.
    /// A refusal when the caller may not make the request at all. An
    /// implementation that cannot scope items must refuse; the default does.
    fn items(
        &self,
        _req: &Request<'_>,
        _action: &'static str,
    ) -> Result<Box<dyn ItemScope>, RestError> {
        Err(RestError::simple(
            403,
            "no permissions for items with the document-level security applied",
        ))
    }
}

/// The scope of the items of one multi-request.
pub trait ItemScope: Send {
    /// What an item naming `names` may read and the view it carries. A
    /// refusal when the caller may not read what the item names.
    fn scope(&self, names: &[&str]) -> Result<ItemView, RestError>;
}

/// What one item may read.
#[derive(Debug, Default)]
pub struct ItemView {
    /// The view the item carries; `None` when none applies.
    pub view: Option<ReadView>,
    /// The names the item may read when the configuration drops forbidden
    /// names and some were dropped (a comma list; empty when none are left);
    /// `None` when the item reads what it named.
    pub only: Option<String>,
}

/// The keys that return field values by a route other than `_source`.
const RETURNING: [&str; 21] = [
    "query_string",
    "simple_query_string",
    "multi_match",
    "more_like_this",
    "wrapper",
    "template",
    "fields",
    "docvalue_fields",
    "stored_fields",
    "script_fields",
    "script",
    "runtime_mappings",
    "highlight",
    "inner_hits",
    "top_hits",
    "collapse",
    "explain",
    "suggest",
    "rescore",
    "pit",
    "scroll",
];

/// The keys a document-level security filter does not reach: a `global`
/// aggregation runs under `match_all`, and a join query or inner hits read
/// other documents of the index.
const UNFILTERED: [&str; 4] = ["global", "has_child", "has_parent", "inner_hits"];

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
    Answer::Rest(RestError::exception(
        403,
        oss_rest::Exception::new(
            "security_exception",
            "no permissions with the field-level security applied to this action",
        ),
    ))
}

/// Whether `pattern` (`*` any run, `?` one character) matches all of `text`.
// ARITH: indices into the two slices, each stepped by one and bounded by their lengths.
#[allow(clippy::arithmetic_side_effects)]
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    // Iterative two-pointer match: at most pattern x text steps, no recursion.
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp + 1;
                    t = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// Whether some text longer than `prefix` and starting with it matches `pattern` (`*` any run,
/// `?` one character): the pattern's states are followed over `prefix` and
/// any state left can be finished by the rest of the text.
// ARITH: positions in the pattern, bounded by its length; at most pattern x prefix steps.
#[allow(clippy::arithmetic_side_effects)]
fn extends(pattern: &[u8], prefix: &[u8]) -> bool {
    // ALLOC: one flag a pattern position, at most the pattern's length.
    let mut now = vec![false; pattern.len() + 1];
    let close = |states: &mut Vec<bool>| {
        for p in 0..pattern.len() {
            if states[p] && pattern[p] == b'*' {
                states[p + 1] = true;
            }
        }
    };
    now[0] = true;
    close(&mut now);
    for &c in prefix {
        // ALLOC: as above.
        let mut next = vec![false; pattern.len() + 1];
        for p in 0..pattern.len() {
            if !now[p] {
                continue;
            }
            match pattern[p] {
                b'*' => next[p] = true,
                b'?' => next[p + 1] = true,
                lit if lit == c => next[p + 1] = true,
                _ => {}
            }
        }
        close(&mut next);
        now = next;
    }
    // A state before the pattern's end can take one more character, so a
    // path really lies below the prefix.
    now.iter().take(pattern.len()).any(|s| *s)
}

impl ReadView {
    /// Whether `name` is a hidden or masked field, a parent path of one or a
    /// child path of one, or a wildcard that could stand for any of those. A
    /// masked entry is read by its field part; its field may hold wildcards.
    fn names(&self, name: &str) -> bool {
        let wild = name.contains(['*', '?']);
        self.hidden
            .iter()
            .map(String::as_str)
            .chain(self.masked.iter().map(|m| oss_types::mask::field_of(m)))
            .any(|h| {
                if h.contains(['*', '?']) {
                    // A field pattern: the name, a parent path of it or a
                    // path below it may match; two patterns are refused.
                    return wild
                        || glob(h.as_bytes(), name.as_bytes())
                        || extends(h.as_bytes(), format!("{name}.").as_bytes())
                        || name.match_indices('.').any(|(i, _)| {
                            name.get(..i)
                                .is_some_and(|p| glob(h.as_bytes(), p.as_bytes()))
                        });
                }
                name == h
                    || name.strip_prefix(h).is_some_and(|r| r.starts_with('.'))
                    || h.strip_prefix(name).is_some_and(|r| r.starts_with('.'))
                    || (wild
                        && (glob(name.as_bytes(), h.as_bytes())
                            || glob(name.as_bytes(), format!("{h}.x").as_bytes())))
            })
    }

    /// Refuses a request that names a hidden field, or asks for a value by a
    /// route that does not go through `_source`: any key or string of the
    /// body, and the URL parameters that carry fields.
    pub(super) fn check(&self, rec: &Recorder, req: &Request<'_>) -> Result<(), Answer> {
        if self.hidden.is_empty() && self.masked.is_empty() {
            return self.check_body(rec);
        }
        // `q` searches every field by default, so it is refused outright.
        if req.param("q").is_some() {
            return Err(refused());
        }
        for name in FIELD_PARAMS {
            // Each comma-separated item, without a `:asc` style suffix.
            if let Some(value) = req.param(name)
                && value
                    .split(',')
                    .any(|item| self.names(item.split(':').next().unwrap_or(item)))
            {
                return Err(refused());
            }
        }
        self.check_body(rec)
    }

    /// The body half of [`Self::check`], for an item that has no URL
    /// parameters of its own.
    pub(super) fn check_body(&self, rec: &Recorder) -> Result<(), Answer> {
        if self.query.is_some() {
            let mut parser = rec.parser();
            while let Some(kind) = parser.next_token() {
                if kind == Kind::FieldName && UNFILTERED.contains(&parser.text()) {
                    return Err(Answer::Rest(RestError::exception(
                        403,
                        oss_rest::Exception::new(
                            "security_exception",
                            "no permissions for a global aggregation, join query or inner hits with the document-level security applied",
                        ),
                    )));
                }
            }
        }
        if self.hidden.is_empty() && self.masked.is_empty() {
            return Ok(());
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
    source.source.masked.clone_from(&view.masked);
    view.salt.as_ref().clone_into(&mut source.source.salt);
    let Some(filter) = &view.query else {
        return Ok(());
    };
    // The suggester reads the shard's terms dictionary, which holds the
    // terms of documents the filter hides.
    if source.suggest.is_some() {
        return Err(Answer::Rest(RestError::simple(
            403,
            "no permissions for [suggest] with the document-level security applied",
        )));
    }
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

    /// The scope of a multi-search's items, when a scope is installed.
    pub(super) fn item_scope(
        &self,
        req: &Request<'_>,
    ) -> Result<Option<Box<dyn ItemScope>>, RestError> {
        match self.scope.get() {
            Some(scope) => scope.items(req, "indices:data/read/search").map(Some),
            None => Ok(None),
        }
    }

    /// The body and view of a `_search` that names no index, under a scope:
    /// the point in time it names holds the index the caller is checked
    /// against, read once more here without moving its deadline (the search
    /// then reads it with the deadline). An id that names no view is left to
    /// the search to answer.
    pub(super) fn read_pit_source(
        &self,
        req: &mut Request<'_>,
    ) -> Result<(oss_reader::dsl::SearchSource, Option<ReadView>), Answer> {
        super::uri_query::read_search_source_deciding(req, self.lookup_docs(), |req, probe| {
            let items = self
                .item_scope(req)
                .map_err(Answer::Rest)?
                .ok_or_else(|| Answer::Rest(RestError::simple(403, "no scope")))?;
            // Without a point in time there is no index to hold the caller to.
            let Some(pit) = probe.pit.as_ref() else {
                return Err(Answer::Rest(RestError::simple(
                    403,
                    "no permissions for [indices:data/read/search] on a search that names no index or point in time",
                )));
            };
            let held = self.read_view(req, &pit.id, None, false)?;
            items
                .scope(&[held.index.as_str()])
                .map(|item| item.view)
                .map_err(Answer::Rest)
        })
    }

    /// Whether the route let this request's single name through unresolved
    /// (see [`ReadScope::deferred`]).
    pub(super) fn deferred(&self, req: &Request<'_>) -> bool {
        self.scope
            .get()
            .is_some_and(|scope| scope.deferred(req, "indices:data/read/search"))
    }

    /// The targets of a request, or for a deferred one the single 403 that
    /// answers a missing name, an unreadable member and several members alike.
    pub(super) fn resolve_for(
        &self,
        req: &mut Request<'_>,
        deferred: bool,
    ) -> Result<super::multi::Targets, RestError> {
        let targets = self.resolve_targets(req);
        if !deferred {
            return targets;
        }
        match targets {
            Ok(super::multi::Targets::One) if req.resolved_from().is_some() => {
                Ok(super::multi::Targets::One)
            }
            // The members stand in the path, so the scope checks each of them and carries one
            // query for all: members whose grants disagree on it are refused.
            Ok(super::multi::Targets::Many(members)) => {
                let written = req.path_param("index").map(|n| n.to_string());
                // ALLOC: one request's names, at most MAX_INDEXES.
                req.rename_path_param_from("index", members.join(","), written.unwrap_or_default());
                Ok(super::multi::Targets::Many(members))
            }
            _ => Err(self.scope.get().map_or_else(
                || RestError::simple(403, "no permissions for [indices:data/read/search]"),
                |scope| scope.denied(req, "indices:data/read/search"),
            )),
        }
    }

    /// Narrows a `_search` or `_count` over a list to the names the caller may
    /// read, when the configuration says to drop the rest.
    pub(super) fn narrow_forbidden(&self, req: &mut Request<'_>) -> Result<(), Answer> {
        let Some(scope) = self.scope.get() else {
            return Ok(());
        };
        let kept = scope
            .kept_names(req, "indices:data/read/search")
            .map_err(Answer::Rest)?;
        if let Some(kept) = kept {
            req.rename_path_param("index", kept);
        }
        Ok(())
    }

    /// The view the request's reads carry, when a scope is installed.
    pub(super) fn security_view(&self, req: &Request<'_>) -> Result<Option<ReadView>, Answer> {
        self.security_view_for(req, "indices:data/read/search")
    }

    /// The view for the action this document-read route authorizes.
    pub(super) fn security_view_for(
        &self,
        req: &Request<'_>,
        action: &'static str,
    ) -> Result<Option<ReadView>, Answer> {
        match self.scope.get() {
            Some(scope) => scope.scope(req, action).map_err(Answer::Rest),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
#[path = "search_scope_tests.rs"]
mod tests;
