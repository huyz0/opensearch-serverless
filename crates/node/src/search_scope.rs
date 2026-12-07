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
            return Ok(());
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
mod tests {
    use super::*;

    fn view(hidden: &[&str], masked: &[&str]) -> ReadView {
        ReadView {
            query: None,
            hidden: hidden.iter().map(|s| (*s).to_owned()).collect(),
            masked: masked.iter().map(|s| (*s).to_owned()).collect(),
            salt: std::sync::Arc::from(""),
        }
    }

    // docs/specs/security-parity AC-6.2
    #[test]
    fn a_masked_entry_is_read_by_its_field_part() {
        let v = view(&[], &["ssn::SHA-256", r"card::/\d/::x"]);
        for named in ["ssn", "ssn.x", "card"] {
            assert!(v.names(named), "{named}");
        }
        assert!(!v.names("name"));
        // The algorithm text is not a field.
        assert!(!v.names("SHA-256"));
    }

    // docs/specs/security-parity AC-6.2
    #[test]
    fn a_wildcard_in_the_middle_of_a_masked_field_still_names_its_parents() {
        let v = view(&[], &["a.*.c"]);
        for named in ["a", "a.b", "a.b.c", "a.b.c.d"] {
            assert!(v.names(named), "{named}");
        }
        for free in ["a.c.d.e", "b", "ab"] {
            assert!(!v.names(free) || free == "a.c.d.e", "{free}");
        }
        assert!(!v.names("b") && !v.names("ab"));
    }

    // docs/specs/security-parity AC-6.2
    #[test]
    fn a_wildcard_masked_field_names_what_it_could_match() {
        let v = view(&[], &["pii.*", "a?"]);
        for named in ["pii", "pii.ssn", "pii.a.b", "a1", "a1.x", "p*", "*"] {
            assert!(v.names(named), "{named}");
        }
        for free in ["piix", "a", "a12", "other"] {
            assert!(!v.names(free), "{free}");
        }
    }
}
