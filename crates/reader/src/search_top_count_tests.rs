//! Tests of `CountUpTo`, the counter a `size: 0` search runs; compiled only
//! under `#[cfg(test)]`.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_search::collector::{ScoreMode, ScoringCollector, TotalHitsRelation};
use lucene_search::index_searcher::IndexSearcher;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use super::CountUpTo;
use crate::dsl::parse_chunks;
use crate::search::search;
use crate::{OpenShard, open_shard};

const DOCS: usize = 3_000;

fn shard() -> OpenShard<Emulator> {
    let config = BudgetConfig::new(16 << 20)
        .with_pool(Pool::Transport, 16 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(256 << 20, 1), buffers);
    let spec = Spec::new("cnt", DOCS)
        .segments_of(1_000)
        .with_keywords(1)
        .with_texts(1);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", "cnt", 0).expect("opens")
}

#[test]
fn counts_exactly_to_the_limit_then_asks_for_unreachable_scores() {
    let mut c = CountUpTo::new(3);
    assert_eq!(c.score_mode(), ScoreMode::TopScores);
    assert_eq!(c.constant_score_hits_needed(), Some(4));
    c.collect(0, 1.0);
    c.collect_range(1, 3, 1.0);
    assert_eq!((c.counted, c.relation()), (3, TotalHitsRelation::EqualTo));
    assert_eq!(c.min_competitive_score(), None);
    assert!(c.add_hits(1));
    assert_eq!(c.counted, 4);
    assert_eq!(c.relation(), TotalHitsRelation::GreaterThanOrEqualTo);
    assert_eq!(c.min_competitive_score(), Some(f32::INFINITY));
    assert_eq!(c.constant_score_hits_needed(), Some(0));
    assert!(c.count_losing_hits(2, 1.0));
    assert_eq!(c.counted, 6);
    // An exact count of everything never prunes.
    let mut all = CountUpTo::new(u64::MAX);
    all.collect(0, 1.0);
    assert_eq!(all.score_mode(), ScoreMode::CompleteNoScores);
    assert_eq!(all.constant_score_hits_needed(), None);
    assert_eq!(all.min_competitive_score(), None);
}

#[test]
fn a_constant_score_count_stops_soon_after_the_limit() {
    let shard = shard();
    let opened = shard.reader.open_segments().expect("opens");
    let segments = opened.as_open_segments();
    let norms = vec![None; segments.len()];
    let searcher = IndexSearcher::new(&segments, &norms).expect("searcher");
    let max_doc = shard.reader.max_doc();
    let all = lucene_search::BooleanQuery {
        must: vec![lucene_search::Clause::MatchAllDocs(
            lucene_search::MatchAllDocsQuery::new(max_doc),
        )],
        ..lucene_search::BooleanQuery::default()
    };
    let mut c = CountUpTo::new(100);
    searcher.search_collector(&all, &mut c).expect("counts");
    assert!(c.counted > 100, "{}", c.counted);
    // Past the limit each segment's walk stops at once, not at its end.
    assert!(c.counted < 1_000, "{} of {DOCS} counted", c.counted);
}

/// How many matches of `query` a size 0 search's counter sees before it
/// stops, with a limit of `limit`.
fn counted(shard: &OpenShard<Emulator>, query: &str, limit: u64) -> u64 {
    let body = format!(r#"{{"size":0,"track_total_hits":{limit},"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let hits = search(shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    assert_eq!((hits.total, hits.exact), (limit, false), "{query}");
    let full = format!(r#"{{"size":0,"track_total_hits":true,"query":{query}}}"#);
    let source = parse_chunks([full.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
        .expect("searches")
        .total
}

#[test]
fn a_scored_or_filtered_count_stops_past_the_limit_too() {
    let shard = shard();
    let opened = shard.reader.open_segments().expect("opens");
    let segments = opened.as_open_segments();
    let norms = vec![None; segments.len()];
    let searcher = IndexSearcher::new(&segments, &norms).expect("searcher");
    for (field, value) in [("k0", "v3"), ("x0", "w1")] {
        let term = lucene_search::Clause::Term(lucene_search::TermQuery::new(
            field,
            value.as_bytes().to_vec(),
        ));
        for query in [
            lucene_search::BooleanQuery {
                must: vec![term.clone()],
                ..lucene_search::BooleanQuery::default()
            },
            lucene_search::BooleanQuery {
                filter: vec![term],
                ..lucene_search::BooleanQuery::default()
            },
        ] {
            let mut c = CountUpTo::new(20);
            searcher.search_collector(&query, &mut c).expect("counts");
            let all = counted(
                &shard,
                &format!(r#"{{"term":{{"{field}":"{value}"}}}}"#),
                20,
            );
            assert!(c.counted > 20, "{field}: {}", c.counted);
            assert!(c.counted < all, "{field}: {} of {all} counted", c.counted);
        }
    }
    // A post_filter narrows the counted query, and a repeat runs from the
    // query cache.
    for _ in 0..3 {
        let body = r#"{"size":0,"track_total_hits":50,"query":{"match":{"x0":"w1"}},"post_filter":{"prefix":{"tag":"t1"}}}"#;
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        let zero = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
        let body = body.replace(r#""size":0"#, r#""size":1"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        let one = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
        assert_eq!((zero.total, zero.exact), (one.total, one.exact));
    }
}

/// `(total, exact)` of `query` with `size` and `track`.
fn total(shard: &OpenShard<Emulator>, query: &str, size: usize, track: &str) -> (u64, bool) {
    let body = format!(r#"{{"size":{size},"track_total_hits":{track},"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let hits = search(shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    (hits.total, hits.exact)
}

#[test]
fn a_size_zero_total_is_the_total_a_search_with_hits_reports() {
    let shard = shard();
    for query in [
        r#"{"match_all":{}}"#,
        r#"{"term":{"tag":"t3"}}"#,
        r#"{"match":{"x0":"w1 u1"}}"#,
        r#"{"bool":{"filter":[{"term":{"k0":"v3"}}],"must":[{"match":{"x0":"w2"}}]}}"#,
        r#"{"range":{"n":{"gte":100,"lt":2500}}}"#,
        r#"{"prefix":{"tag":"t1"}}"#,
        r#"{"wildcard":{"tag":"t*"}}"#,
        r#"{"terms":{"tag":["t1","t2","t3"]}}"#,
        r#"{"constant_score":{"filter":{"term":{"k0":"v1"}}}}"#,
        r#"{"bool":{"should":[{"term":{"k0":"v1"}},{"match":{"x0":"w2"}}]}}"#,
        r#"{"bool":{"must_not":[{"term":{"k0":"v1"}}]}}"#,
    ] {
        for track in [
            "0", "1", "10", "187", "188", "189", "500", "999", "1000", "1001", "2999", "3000",
            "10000", "true",
        ] {
            assert_eq!(
                total(&shard, query, 0, track),
                total(&shard, query, 1, track),
                "{query} track_total_hits {track}"
            );
        }
    }
    // A post_filter narrows the counted query, and a repeat runs from the
    // query cache.
    for _ in 0..3 {
        let body = r#"{"size":0,"track_total_hits":50,"query":{"match":{"x0":"w1"}},"post_filter":{"prefix":{"tag":"t1"}}}"#;
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        let zero = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
        let body = body.replace(r#""size":0"#, r#""size":1"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        let one = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
        assert_eq!((zero.total, zero.exact), (one.total, one.exact));
    }
}
