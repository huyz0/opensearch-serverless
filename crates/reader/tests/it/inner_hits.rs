//! `inner_hits` of a nested query over a nested index: which queries are searched
//! for them, what each reports, and what is refused.

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_reader::dsl::parse_chunks;
use oss_reader::search::{Hits, ShardError, search};
use oss_reader::{OpenShard, open_shard};
use oss_testkit::index::{Spec, blobs};

fn shard(deep: bool) -> OpenShard<Emulator> {
    let spec = Spec::new("inner", 12).segments_of(4);
    let spec = if deep {
        spec.with_nested_deep()
    } else {
        spec.with_nested()
    };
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

fn run(shard: &OpenShard<Emulator>, query: &str) -> Result<Hits, ShardError> {
    let body = format!(r#"{{"size":20,"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

fn nested(inner: &str, hits: &str) -> String {
    format!(r#"{{"nested":{{"path":"c","query":{inner},"inner_hits":{hits}}}}}"#)
}

const CHILD: &str = r#"{"term":{"c.w":"w3-1"}}"#;

fn refusal(r: Result<Hits, ShardError>) -> String {
    format!("{:?}", r.expect_err("refused").failure)
}

#[test]
fn a_nested_query_reports_its_matching_children_and_where_they_sit() {
    let shard = shard(false);
    let got = run(&shard, &nested(CHILD, r#"{"name":"kids","size":5}"#)).expect("searches");
    assert_eq!(got.hits.len(), 1);
    assert_eq!(got.inner.len(), 1);
    let r = &got.inner[0].results[0];
    assert_eq!(got.inner[0].doc, got.hits[0].doc);
    assert_eq!((r.name.as_str(), r.path.as_str()), ("kids", "c"));
    assert_eq!((r.total, r.hits.len()), (1, 1));
    // the second of the parent's two children
    assert_eq!(r.offsets, [1]);
    assert!(r.max_score.is_some_and(|s| s > 0.0));
    assert!(r.matched.is_empty());
    // unnamed: the path is the name
    let got = run(&shard, &nested(CHILD, "{}")).expect("searches");
    assert_eq!(got.inner[0].results[0].name, "c");
}

#[test]
fn the_nested_query_is_found_inside_each_wrapper_that_returns_its_parents() {
    let shard = shard(false);
    let inner = nested(CHILD, r#"{"size":5}"#);
    let wrapped = [
        format!(r#"{{"bool":{{"must":[{inner}]}}}}"#),
        format!(r#"{{"bool":{{"should":[{inner}]}}}}"#),
        format!(r#"{{"bool":{{"filter":[{inner}]}}}}"#),
        format!(r#"{{"bool":{{"_name":"w","must":[{inner}]}}}}"#),
        format!(r#"{{"constant_score":{{"filter":{inner}}}}}"#),
        format!(r#"{{"dis_max":{{"queries":[{inner}]}}}}"#),
        format!(r#"{{"function_score":{{"query":{inner},"boost":2}}}}"#),
    ];
    for q in wrapped {
        let got = run(&shard, &q).unwrap_or_else(|e| panic!("{q}: {:?}", e.failure));
        assert_eq!(got.hits.len(), 1, "{q}");
        assert_eq!(got.inner.len(), 1, "{q}");
        assert_eq!(got.inner[0].results[0].total, 1, "{q}");
    }
}

#[test]
fn only_the_children_of_the_path_are_reported() {
    // Grandchildren are nested documents too: a child query that does not name
    // its path would count them.
    let shard = shard(true);
    let got = run(&shard, &nested(r#"{"match_all":{}}"#, r#"{"size":10}"#)).expect("searches");
    let r = &got.inner[0].results[0];
    assert_eq!(r.total, 2);
    assert_eq!(r.hits.len(), 2);
    assert_eq!(r.offsets, [0, 1]);
}

#[test]
fn the_inner_window_may_reach_its_limit_and_no_further() {
    let shard = shard(false);
    run(&shard, &nested(CHILD, r#"{"from":60,"size":40}"#)).expect("at the limit");
    let said = refusal(run(&shard, &nested(CHILD, r#"{"from":60,"size":41}"#)));
    assert!(said.contains("Inner result window is too large"), "{said}");
}

#[test]
fn a_path_that_is_not_nested_is_refused_unless_unmapped_is_ignored() {
    let shard = shard(false);
    let q = |extra: &str| {
        format!(
            r#"{{"nested":{{"path":"nope","query":{{"match_all":{{}}}},"inner_hits":{{}}{extra}}}}}"#
        )
    };
    let said = refusal(run(&shard, &q("")));
    assert!(said.contains("failed to find nested object"), "{said}");
    let got = run(&shard, &q(r#","ignore_unmapped":true"#)).expect("ignored");
    assert!(got.inner.is_empty());
}

#[test]
fn a_name_may_be_used_once_and_a_nested_query_inside_another_is_refused() {
    let shard = shard(true);
    let one = nested(CHILD, r#"{"name":"same"}"#);
    let said = refusal(run(
        &shard,
        &format!(r#"{{"bool":{{"must":[{one},{one}]}}}}"#),
    ));
    assert!(said.contains("already contains an entry"), "{said}");
    let deep = nested(r#"{"term":{"c.d.v":"v3-1"}}"#, r#"{"name":"d"}"#)
        .replace(r#""path":"c""#, r#""path":"c.d""#);
    let said = refusal(run(&shard, &deep));
    assert!(said.contains("inside another"), "{said}");
}

#[test]
fn the_names_of_the_queries_a_child_matched_are_reported_without_a_score() {
    let shard = shard(false);
    let inner = r#"{"bool":{"must":[{"term":{"c.w":{"value":"w3-1","_name":"hit"}}}]}}"#;
    let got = run(&shard, &nested(inner, r#"{"size":5}"#)).expect("searches");
    let r = &got.inner[0].results[0];
    assert_eq!(r.matched.len(), 1);
    assert_eq!(r.matched[0].len(), 1);
    assert_eq!(r.matched[0][0].0, "hit");
    assert!(r.matched[0][0].1.is_nan());
}
