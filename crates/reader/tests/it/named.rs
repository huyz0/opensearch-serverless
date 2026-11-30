//! `matched_queries` over a plain index: which wrappers, rescores and aggregation filters
//! contribute names, and the limit on how many names a search may hold.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("named", 40).segments_of(10);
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

fn run(shard: &OpenShard<Emulator>, body: &str) -> Result<Hits, String> {
    let source = parse_chunks([body.as_bytes()]).map_err(|e| e.into_failure().reason)?;
    search(shard, "idx", &source, &Analyzer::standard(None)).map_err(|e| format!("{:?}", e.failure))
}

/// The names matched by the hit for document `doc`.
fn names(hits: &Hits, doc: i32) -> Vec<String> {
    let at = hits.hits.iter().position(|h| h.doc == doc).expect("hit");
    hits.matched[at].iter().map(|(n, _)| n.clone()).collect()
}

fn tag(name: &str, t: &str) -> String {
    format!(r#"{{"term":{{"tag":{{"value":"{t}","_name":"{name}"}}}}}}"#)
}

#[test]
fn names_inside_dis_max_function_score_and_constant_score_are_matched() {
    let shard = shard();
    // document 3 has tag t3, document 5 has t5
    let body = format!(
        r#"{{"size":40,"query":{{"bool":{{"should":[
            {{"dis_max":{{"queries":[{}, {}]}}}},
            {{"function_score":{{"query":{},"functions":[{{"weight":2}}]}}}},
            {{"constant_score":{{"filter":{}}}}}
        ]}}}}}}"#,
        tag("dis_a", "t3"),
        tag("dis_b", "t5"),
        tag("fs", "t3"),
        tag("cs", "t5"),
    );
    let got = run(&shard, &body).expect("searches");
    assert_eq!(names(&got, 3), ["dis_a", "fs"]);
    assert_eq!(names(&got, 5), ["dis_b", "cs"]);
}

#[test]
fn the_post_filter_the_rescore_and_aggregation_filters_name_queries_too() {
    let shard = shard();
    let body = format!(
        r#"{{"size":40,"query":{{"match_all":{{}}}},
        "post_filter":{pf},
        "rescore":{{"window_size":40,"query":{{"rescore_query":{rq}}}}},
        "aggs":{{"outer":{{"filters":{{"filters":{{"x":{outer}}}}},
            "aggs":{{"inner":{{"filters":{{"filters":{{"y":{inner}}}}}}}}}}}}}}}"#,
        pf = tag("post", "t4"),
        rq = tag("rescored", "t4"),
        outer = tag("agg_outer", "t4"),
        inner = tag("agg_inner", "t4"),
    );
    let got = run(&shard, &body).expect("searches");
    // the post filter leaves the tag t4 documents
    assert_eq!(
        names(&got, 4),
        ["post", "rescored", "agg_outer", "agg_inner"]
    );
}

#[test]
fn a_name_used_in_two_places_is_listed_once() {
    let shard = shard();
    let body = format!(
        r#"{{"size":40,"query":{q},"post_filter":{q}}}"#,
        q = tag("same", "t2")
    );
    let got = run(&shard, &body).expect("searches");
    assert_eq!(names(&got, 2), ["same"]);
}

fn with_names(n: usize) -> String {
    let should: Vec<String> = (0..n).map(|i| tag(&format!("n{i}"), "t1")).collect();
    format!(
        r#"{{"size":40,"query":{{"bool":{{"should":[{}]}}}}}}"#,
        should.join(",")
    )
}

#[test]
fn a_search_may_hold_sixty_four_names_and_no_more() {
    let shard = shard();
    let got = run(&shard, &with_names(64)).expect("sixty-four");
    assert_eq!(names(&got, 1).len(), 64);
    let said = run(&shard, &with_names(65)).expect_err("sixty-five");
    assert!(said.contains("too many named queries [65]"), "{said}");
}
