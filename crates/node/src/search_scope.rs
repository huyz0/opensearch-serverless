//! Document-level security on a search: the query a role's `dls` puts on a
//! read is ANDed onto the request's own
//! ([ADR 0095](../../../docs/adr/0095-document-level-security-filters-at-the-route-fail-closed.md)).

use oss_blob::BlobStore;
use oss_reader::dsl::{BoolQuery, Query, Recorder, SearchSource, source};
use oss_rest::{Request, RestError};

use super::{Answer, SearchService, bad_request};

/// Where a request's document-level security filter comes from.
pub trait ReadScope: Send + Sync {
    /// The query (a JSON object) the request's reads must also match; `None`
    /// when none applies. A refusal when the caller may not read what the
    /// request names, or when the filter cannot be made safely.
    fn scope(&self, req: &Request<'_>) -> Result<Option<String>, RestError>;
}

/// `source`'s query, narrowed to the documents `filter` matches. The
/// request's own query keeps its scoring; without one the filter narrows a
/// match-all.
pub(super) fn narrow(source: &mut SearchSource, filter: &str) -> Result<(), Answer> {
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
    /// Installs where a request's document-level security filter comes from.
    /// False when one is installed already.
    pub fn set_read_scope(&self, scope: std::sync::Arc<dyn ReadScope>) -> bool {
        self.scope.set(scope).is_ok()
    }

    /// Narrows `source` to what the caller's roles may read, when a scope is
    /// installed.
    pub(super) fn scope_source(
        &self,
        req: &Request<'_>,
        source: &mut SearchSource,
    ) -> Result<(), Answer> {
        let Some(scope) = self.scope.get() else {
            return Ok(());
        };
        match scope.scope(req).map_err(Answer::Rest)? {
            Some(filter) => narrow(source, &filter),
            None => Ok(()),
        }
    }
}
