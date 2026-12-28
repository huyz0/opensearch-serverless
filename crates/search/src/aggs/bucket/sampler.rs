//! `sampler`: `SamplerAggregationBuilder.parse`, `SamplerAggregator` and
//! `BestDocsDeferringCollector` at OpenSearch 3.10.0. The shard's top
//! `shard_size` documents by the query's score are found first, with
//! `TopScoreDocCollector`'s ties to the lower document; the aggregation is then
//! a `filter` matching exactly those documents, with their scores, so its
//! sub-aggregations see only the sample, as the deferred replay feeds them.

use std::collections::HashMap;

use lucene_search::collector::TopDocsCollector;
use lucene_search::extended_query::{DocAndScoreQuery, ExtendedQuery};
use lucene_search::field_norms::FieldNorms;
use lucene_search::index_searcher::IndexSearcher;
use lucene_search::multi_segment::OpenSegment;
use lucene_search::{BooleanQuery, Clause};

use crate::aggs::bucket::filters::FiltersSpec;
use crate::aggs::metric::{Metric, MetricAgg};
use crate::dsl::Query;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::int_value;
use crate::search::ShardError;

/// `SamplerAggregationBuilder.DEFAULT_SHARD_SAMPLE_SIZE`.
pub const DEFAULT_SHARD_SIZE: usize = 100;

/// A `sampler` body, the parser on its start: a `filter` whose one query is
/// stood in for until [`resolve`] knows the sample.
pub fn parse_sampler_body(p: &mut Parser<'_>, name: &str) -> Result<FiltersSpec, DslError> {
    let mut shard_size = None;
    let mut key = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => key = p.text(),
            Some(Kind::Number) if key == "shard_size" => shard_size = Some(int_value(p)?),
            Some(_) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message. The missing quote is stock's.
                    format!("Unsupported property \"{key}\" for aggregation \"{name}"),
                ));
            }
        }
    }
    // `TopScoreDocCollectorManager`'s check, made when the request is read.
    let shard_size = match shard_size {
        None => DEFAULT_SHARD_SIZE,
        Some(n) => usize::try_from(n).ok().filter(|&n| n > 0).ok_or_else(|| {
            DslError::illegal(
                "numHits must be > 0; please use TotalHitCountCollector if you just need the total hit count",
            )
        })?,
    };
    Ok(FiltersSpec {
        single: true,
        sample: Some(shard_size),
        // ALLOC: one filter, bounded by the body's recording.
        filters: vec![("0".to_owned(), Query::MatchAll { boost: 1.0 })],
        ..FiltersSpec::default()
    })
}

/// The refusal of a `sampler` beneath another aggregation, whose sample
/// stock takes once a parent bucket.
fn refuse_nested(aggs: &[MetricAgg]) -> Result<(), ShardError> {
    for agg in aggs {
        if agg.metric == Metric::Sampler {
            return Err(ShardError::bad_request(crate::failure::Failure::plain(
                "illegal_argument_exception",
                "a [sampler] aggregation beneath another aggregation is not supported by this node yet",
            )));
        }
        refuse_nested(&agg.subs)?;
    }
    Ok(())
}

/// Replaces the stand-in query of each top-level `sampler` in `plans` (one
/// list an aggregation, its own query first) with the documents of its
/// sample: the top `shard_size` of `query` on `segments`, at most the
/// shard's `max_doc`. One scoring pass a `sampler` over segments already
/// open; no blob request.
pub fn resolve(
    aggs: &[MetricAgg],
    plans: &mut [Vec<BooleanQuery>],
    segments: &[OpenSegment<'_>],
    norms: &[Option<&HashMap<String, FieldNorms<'_>>>],
    query: &BooleanQuery,
    max_doc: i32,
) -> Result<(), ShardError> {
    for (agg, plan) in aggs.iter().zip(plans.iter_mut()) {
        refuse_nested(&agg.subs)?;
        let Some(size) = agg.filters.as_deref().and_then(|s| s.sample) else {
            continue;
        };
        let cap = usize::try_from(max_doc).unwrap_or(0).max(1);
        let mut collector = TopDocsCollector::new(size.min(cap));
        let searcher = IndexSearcher::new(segments, norms).map_err(ShardError::engine)?;
        searcher
            .search_collector(query, &mut collector)
            .map_err(ShardError::engine)?;
        // ALLOC: one entry a sampled document, at most `shard_size` and the shard's.
        let pairs = collector
            .top_docs()
            .iter()
            .map(|h| (h.doc_id, h.score))
            // ALLOC: as above.
            .collect();
        // ALLOC: one base a segment.
        let bases: Vec<i32> = segments.iter().map(|s| s.doc_base).collect();
        let sample = DocAndScoreQuery::new(pairs, &bases);
        if let Some(own) = plan.first_mut() {
            *own = BooleanQuery {
                // ALLOC: one clause and box a `sampler`.
                must: vec![Clause::Extended(Box::new(ExtendedQuery::DocAndScore(
                    sample,
                )))],
                ..BooleanQuery::default()
            };
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "sampler_tests.rs"]
mod tests;
