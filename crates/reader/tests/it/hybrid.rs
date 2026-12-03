//! The shard side of a `hybrid` search: what its aggregations cover and what it
//! refuses, over a plain index of four segments.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

/// Documents `i` with tag `t<i % 16>`, numbered `n = i`.
fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("hybrid", 100).segments_of(25).with_texts(1);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = Arc::new(PooledStore::new(Emulator::new(64 << 20, 1), buffers));
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(store, cache, "", &spec.name, 0).expect("opens")
}

const SUBS: &str = r#"{"term":{"tag":"t2"}},{"term":{"tag":"t3"}}"#;
const AGGS: &str = r#""aggs":{"n":{"stats":{"field":"n"}},"tags":{"terms":{"field":"tag"}}}"#;

fn run(shard: &OpenShard<Emulator>, query: &str, rest: &str) -> Hits {
    let body = format!(r#"{{{query},{rest}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None)).expect("searches")
}

fn hybrid(extra: &str) -> String {
    format!(r#""query":{{"hybrid":{{"queries":[{SUBS}]{extra}}}}}"#)
}

#[test]
fn aggregations_cover_the_union_of_the_sub_queries_whatever_the_page_and_the_total() {
    let shard = shard();
    let plain = run(
        &shard,
        &format!(r#""query":{{"bool":{{"should":[{SUBS}],"minimum_should_match":"1"}}}}"#),
        &format!(r#""size":0,{AGGS}"#),
    );
    assert_eq!(plain.aggregations.len(), 2);
    for (track, rest_total) in [("true", true), ("false", false)] {
        let got = run(
            &shard,
            &hybrid(r#","pagination_depth":1"#),
            &format!(r#""size":1,"track_total_hits":{track},{AGGS}"#),
        );
        assert_eq!(got.aggregations, plain.aggregations, "track {track}");
        assert_eq!(got.hits.len(), 2, "one hit from each sub-query");
        if rest_total {
            assert_eq!(got.total, plain.total);
        } else {
            assert_eq!(got.total, 0);
        }
    }
    let none = run(&shard, &hybrid(""), r#""size":5,"track_total_hits":false"#);
    assert!(none.aggregations.is_empty());
}

#[test]
fn what_is_not_fused_is_refused_by_name_with_a_501() {
    for (name, rest) in [
        (
            "sort by score alone, ascending",
            r#""sort":[{"_score":"asc"}]"#,
        ),
        (
            "min_score with a sort",
            r#""sort":[{"n":"asc"}],"min_score":1"#,
        ),
        (
            "track_scores with a sort",
            r#""sort":[{"n":"asc"}],"track_scores":true"#,
        ),
        (
            "search_after without a sort by fields",
            r#""search_after":[1]"#,
        ),
        (
            "collapse with a sort",
            r#""collapse":{"field":"tag"},"sort":[{"n":"asc"}]"#,
        ),
        (
            "collapse with inner_hits",
            r#""collapse":{"field":"tag","inner_hits":{"name":"g"}}"#,
        ),
    ] {
        let body = format!(r#"{{{},{rest}}}"#, hybrid(""));
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        let refused = oss_reader::hybrid::refusal(&source).expect_err(name);
        assert_eq!(refused.status, 501, "{name}");
        assert!(
            format!("{:?}", refused.failure).contains(&format!("[{name}]")),
            "{name}"
        );
    }
    let ok = parse_chunks([format!("{{{}}}", hybrid("")).as_bytes()]).expect("parses");
    assert!(oss_reader::hybrid::refusal(&ok).is_ok());
    assert!(!oss_reader::hybrid::field_sorted(&ok));
    for (sorted, rest) in [
        (true, r#""sort":[{"n":"asc"}],"search_after":[3]"#),
        (false, r#""sort":["_score"]"#),
        (false, r#""sort":[{"_score":"desc"}]"#),
    ] {
        let body = format!("{{{},{rest}}}", hybrid(""));
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        assert!(oss_reader::hybrid::refusal(&source).is_ok(), "{rest}");
        assert_eq!(oss_reader::hybrid::field_sorted(&source), sorted, "{rest}");
    }
    let with_aggs =
        parse_chunks([format!("{{{},{AGGS}}}", hybrid("")).as_bytes()]).expect("parses");
    assert!(oss_reader::hybrid::refusal(&with_aggs).is_ok());
}

#[test]
fn a_post_filter_narrows_the_hits_and_the_total_but_not_the_aggregations() {
    let shard = shard();
    // Tags t2 and t3 match; of them only the t2 documents pass the filter.
    let both = run(
        &shard,
        &hybrid(""),
        &format!(r#""size":50,"track_total_hits":true,{AGGS}"#),
    );
    let filtered = run(
        &shard,
        &hybrid(""),
        &format!(
            r#""size":50,"track_total_hits":true,"post_filter":{{"term":{{"tag":"t2"}}}},{AGGS}"#
        ),
    );
    assert!(
        filtered.total > 0 && filtered.total < both.total,
        "{} of {}",
        filtered.total,
        both.total
    );
    assert_eq!(filtered.hits.len() as u64, filtered.total);
    assert!(
        filtered.hits.iter().all(|h| h.doc % 16 == 2),
        "only t2 documents"
    );
    assert_eq!(filtered.parts.as_ref().map(|p| p.lists.len()), Some(2));
    assert_eq!(filtered.aggregations, both.aggregations);
}

#[test]
fn a_min_score_is_left_to_the_fused_scores_not_the_sub_queries_or_the_aggregations() {
    let shard = shard();
    let rest = format!(r#""size":50,"track_total_hits":true,{AGGS}"#);
    let plain = run(&shard, &hybrid(""), &rest);
    // A minimum no raw score reaches would empty every sub-query's own pass.
    let cut = run(&shard, &hybrid(""), &format!(r#""min_score":100,{rest}"#));
    assert_eq!(cut.hits, plain.hits);
    assert_eq!(cut.total, plain.total);
    assert_eq!(cut.aggregations, plain.aggregations);
    assert_eq!(cut.parts, plain.parts);
}

#[test]
fn a_highlight_is_planned_over_every_sub_query_s_query() {
    use lucene_search::Clause;
    let shard = shard();
    let got = run(
        &shard,
        &hybrid(""),
        r#""size":50,"highlight":{"fields":{"tag":{}}}"#,
    );
    let plan = got.highlight.expect("a plan");
    assert_eq!(plan.fields.len(), 1);
    let Clause::Boolean(joined) = &plan.query else {
        panic!("{:?}", plan.query)
    };
    assert_eq!(joined.should.len(), 2, "one clause a sub-query: {joined:?}");
}

#[test]
fn a_sub_query_with_no_hit_adds_no_clause_to_the_highlight_plan() {
    use lucene_search::Clause;
    let shard = shard();
    let none = r#"{"term":{"tag":"nothing"}}"#;
    let body = format!(
        r#"{{"query":{{"hybrid":{{"queries":[{none},{{"term":{{"tag":"t2"}}}}]}}}},"size":50,"highlight":{{"fields":{{"tag":{{}}}}}}}}"#
    );
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let got = search(&shard, "idx", &source, &Analyzer::standard(None)).expect("searches");
    let plan = got.highlight.expect("a plan");
    assert_eq!(plan.fields.len(), 1);
    let Clause::Boolean(joined) = &plan.query else {
        panic!("{:?}", plan.query)
    };
    assert_eq!(joined.should.len(), 1, "{joined:?}");
}

#[test]
fn a_collapse_leaves_the_sub_queries_ungrouped_and_keys_each_hit_by_its_group() {
    let shard = shard();
    let rest = r#""size":50,"collapse":{"field":"tag"}"#;
    let plain = run(&shard, &hybrid(""), r#""size":50"#);
    let grouped = run(&shard, &hybrid(""), rest);
    // Every sub-query keeps all its hits; the merge takes one a group.
    assert_eq!(grouped.hits.len(), plain.hits.len());
    assert_eq!(grouped.parts.as_ref().map(|p| p.lists.len()), Some(2));
    let keys = grouped
        .parts
        .as_ref()
        .and_then(|p| p.keys.as_ref())
        .expect("keys");
    assert_eq!(keys.len(), grouped.hits.len());
    assert!(keys.iter().all(Option::is_some));
    assert!(plain.parts.expect("parts").keys.is_none());
    // A field that cannot group is refused as for any search.
    let bad = parse_chunks([
        format!("{{{},\"collapse\":{{\"field\":\"nope\"}}}}", hybrid("")).as_bytes(),
    ])
    .expect("parses");
    assert!(
        search(&shard, "idx", &bad, &Analyzer::standard(None)).is_err(),
        "an unmapped collapse field"
    );
}

#[test]
fn an_explain_is_given_once_over_the_union_with_one_detail_a_sub_query() {
    let shard = shard();
    let plain = run(&shard, &hybrid(""), r#""size":50"#);
    let explained = run(&shard, &hybrid(""), r#""size":50,"explain":true"#);
    assert_eq!(explained.hits.len(), plain.hits.len());
    assert_eq!(explained.explanations.len(), explained.hits.len());
    assert!(plain.explanations.is_empty());
    for e in &explained.explanations {
        assert_eq!(e.description, "combined score of:");
        assert_eq!(e.details.len(), 2);
        // The root holds the best of the sub-queries' values.
        let best = e.details.iter().map(|d| d.value).fold(0.0_f32, f32::max);
        assert!((f64::from(best) - f64::from(e.value)).abs() < 1e-9);
    }
}
