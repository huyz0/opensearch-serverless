//! The writer's check of a stored percolator query, as
//! `PercolatorFieldMapper.parse` (modules/percolator, OpenSearch 3.10.0)
//! makes it: the query is parsed and built against the index mapping with the
//! reader's query parser, and a refusal fails the index request. A query that
//! reads another document (a `terms` lookup, a `wrapper`) is refused by the
//! parse, so verifying it from `_source` never reads one.

use std::sync::{Arc, Mutex, PoisonError};

use lucene_analysis::Analyzer;
use oss_doc::document::PercolatorAnalyzer;
use oss_doc::mapping::{Mapping, MappingError};
use oss_ext::analyzer::Token;
use oss_reader::dsl::queries::More;
use oss_reader::dsl::{Query, Recorder, SearchSource};
use oss_reader::failure::Failure;
use oss_reader::lucene_query::{QueryContext, to_lucene};
use oss_reader::mapping::Mapping as ReaderMapping;
use oss_reader::pinned::PinnedTokens;
use oss_rest::json::{Limits, Tokenizer};

/// The most bytes a stored query's recorded tokens may take: a document's
/// bound.
const MAX_QUERY_RECORDED_BYTES: usize = 4 << 20;

/// Checks the stored queries of one shard. It keeps the reader's form of
/// the last mapping it was shown, so a run of documents parses it once.
#[derive(Default)]
pub(crate) struct QueryCheck {
    last: Mutex<Option<(String, Arc<ReaderMapping>)>>,
}

/// A reader refusal as the writer reports it, its causes kept.
fn refusal(f: &Failure) -> MappingError {
    let e = MappingError::of_kind(f.kind, &f.reason);
    match &f.cause {
        Some(cause) => e.caused_by(refusal(cause)),
        None => e,
    }
}

impl QueryCheck {
    /// The reader's form of `mapping`.
    fn reader_mapping(&self, mapping: &Mapping) -> Result<Arc<ReaderMapping>, MappingError> {
        let json = mapping.to_json();
        let mut last = self.last.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((seen, parsed)) = last.as_ref()
            && *seen == json
        {
            return Ok(Arc::clone(parsed));
        }
        // The writer took the mapping only with pins the index holds.
        let pins = mapping.ext_analyzer_names();
        let parsed = Arc::new(ReaderMapping::from_json_pinned(&json, &pins).map_err(|e| {
            // ALLOC: error path; one message.
            MappingError::unsupported(&format!("a percolator query over this mapping: {e}"))
        })?);
        *last = Some((json, Arc::clone(&parsed)));
        Ok(parsed)
    }
}

/// `query` read as a search body's `query`.
fn parse(query: &str) -> Result<Query, Failure> {
    // ALLOC: one body a stored query, bounded by the document's bytes.
    let body = format!("{{\"query\":{query}}}");
    let mut rec = Recorder::new(MAX_QUERY_RECORDED_BYTES);
    let mut t = Tokenizer::new(Limits::default());
    t.feed(body.as_bytes(), &mut rec)
        .and_then(|()| t.finish(&mut rec))
        .map_err(|e| e.into_failure())?;
    let source = SearchSource::parse(&rec).map_err(|e| e.into_failure())?;
    Ok(source.query.unwrap_or(Query::MatchAll { boost: 1.0 }))
}

/// `PercolatorFieldMapper.verifyQuery`: `has_child` and `has_parent` are
/// refused, at the top or inside the compound queries Java looks into.
fn verify(query: &Query) -> Result<(), MappingError> {
    let refused = |name: &str| {
        Err(MappingError::of_kind(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            &format!("the [{name}] query is unsupported inside a percolator query"),
        ))
    };
    match query {
        Query::Named(named) => verify(&named.query),
        Query::Bool(b) => b
            .filter
            .iter()
            .chain(&b.must)
            .chain(&b.must_not)
            .chain(&b.should)
            .try_for_each(verify),
        Query::More(more) => match more.as_ref() {
            More::HasJoin(j, _) if j.child => refused("has_child"),
            More::HasJoin(..) => refused("has_parent"),
            More::ConstantScore { filter, .. } => verify(filter),
            More::FunctionScore(f, _) => f.query.as_ref().map_or(Ok(()), verify),
            More::Boosting {
                positive, negative, ..
            } => {
                verify(negative)?;
                verify(positive)
            }
            More::DisMax { queries, .. } => queries.iter().try_for_each(verify),
            _ => Ok(()),
        },
        _ => Ok(()),
    }
}

/// Text in a field an extension analyses, as the check reads it: no tokens.
/// The writer runs no analyzer extension, and the check keeps only whether
/// the query builds; the reader verifies the query from `_source` with the
/// field's own module.
struct NoTokens;

impl PinnedTokens for NoTokens {
    fn tokens(&self, _: &str, _: &str) -> Result<Vec<Token>, String> {
        // ALLOC: empty; no allocation.
        Ok(Vec::new())
    }
}

impl PercolatorAnalyzer for QueryCheck {
    fn analyze(&self, mapping: &Mapping, field: &str, query: &str) -> Result<(), MappingError> {
        let _ = field;
        let reader_mapping = self.reader_mapping(mapping)?;
        let query = parse(query).map_err(|f| refusal(&f))?;
        verify(&query)?;
        let analyzer = Analyzer::standard(None);
        let cx = QueryContext {
            mapping: &reader_mapping,
            analyzer: &analyzer,
            max_doc: 0,
            knn: None,
            pinned: Some(&NoTokens),
            now_millis: Some(super::now_millis().try_into().unwrap_or(i64::MAX)),
            shard: None,
            volatile: None,
        };
        to_lucene(&query, &cx).map(|_| ()).map_err(|f| refusal(&f))
    }
}

#[cfg(test)]
#[path = "percolator_check_tests.rs"]
mod tests;
