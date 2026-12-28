//! Counts the live root documents of a shard reader that a query matches,
//! as an indexed search would match them: the check a migration makes of
//! its source while every source shard is held, against the target's live
//! document count.

use lucene_analysis::Analyzer;
use lucene_search::directory_reader::DirectoryReader;
use lucene_search::index_searcher::{IndexSearcher, SegmentNorms};
use oss_rest::json::{Limits, Tokenizer};

use crate::dsl::queries::nested_build::skip_nested;
use crate::dsl::{Query, Recorder, SearchSource};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, to_lucene};
use crate::mapping::Mapping;
use crate::unmapped::Unmapped;

/// The most bytes a counted query's recorded tokens may take.
const MAX_QUERY_RECORDED_BYTES: usize = 1 << 20;

/// A query parsed once, over the mapping of the index it counts.
#[derive(Debug)]
pub struct MatchCount {
    query: Query,
    mapping: Mapping,
}

fn message(f: &Failure) -> String {
    // ALLOC: error path; one message.
    format!("{}: {}", f.kind, f.reason)
}

impl MatchCount {
    /// Parses `query`, the JSON of one query object, over `mapping`.
    ///
    /// # Errors
    ///
    /// The query does not parse.
    pub fn new(query: &str, mapping: Mapping) -> Result<Self, String> {
        // ALLOC: one body, bounded by the query's bytes.
        let body = format!("{{\"query\":{query}}}");
        let mut rec = Recorder::new(MAX_QUERY_RECORDED_BYTES);
        let mut t = Tokenizer::new(Limits::default());
        t.feed(body.as_bytes(), &mut rec)
            .and_then(|()| t.finish(&mut rec))
            .map_err(|e| message(&e.into_failure()))?;
        let source = SearchSource::parse(&rec).map_err(|e| message(&e.into_failure()))?;
        Ok(Self {
            query: source.query.unwrap_or(Query::MatchAll { boost: 1.0 }),
            mapping,
        })
    }

    /// Builds the query over the mapping once, with no reader, so a query
    /// this node cannot count is refused before anything is copied.
    ///
    /// # Errors
    ///
    /// The query does not build over the mapping.
    pub fn check(&self) -> Result<(), String> {
        let analyzer = Analyzer::standard(None);
        to_lucene(&self.query, &self.context(&analyzer, 0))
            .map(|_| ())
            .map_err(|f| message(&f))
    }

    fn context<'a>(&'a self, analyzer: &'a Analyzer, max_doc: i32) -> QueryContext<'a> {
        QueryContext {
            mapping: &self.mapping,
            analyzer,
            max_doc,
            knn: None,
            pinned: None,
            custom: None,
            now_millis: None,
            shard: None,
            volatile: None,
            unmapped: Unmapped::Refuse,
        }
    }

    /// The live root documents of `reader` the query matches: nested
    /// children are never counted.
    ///
    /// # Errors
    ///
    /// The query does not build over the mapping, or the reader fails.
    pub fn count(&self, reader: &DirectoryReader) -> Result<u64, String> {
        let analyzer = Analyzer::standard(None);
        let cx = self.context(&analyzer, reader.max_doc());
        let built = to_lucene(&self.query, &cx).map_err(|f| message(&f))?;
        let built = skip_nested(built, &self.mapping);
        // ALLOC: one open segment a segment of the reader; error path, one message.
        let mut opened = reader.open_segments().map_err(|e| e.to_string())?;
        if crate::search_query_fields::has_points(&built) {
            // ALLOC: error path; one message.
            opened.open_points().map_err(|e| e.to_string())?;
        }
        let segments = opened.as_open_segments();
        // A count scores nothing: no segment's norms are read.
        // ALLOC: one entry a segment.
        let norms: Vec<SegmentNorms<'_, '_>> = vec![None; segments.len()];
        let searcher = IndexSearcher::new(&segments, &norms).map_err(|e| e.to_string())?;
        searcher.count(&built).map_err(|e| e.to_string())
    }
}
