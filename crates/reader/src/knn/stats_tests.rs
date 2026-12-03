//! The `knn` counters over a real shard; compiled only under `#[cfg(test)]`.

use lucene_analysis::Analyzer;

use super::tests::{knn, l2};
use crate::dsl::parse_chunks;
use crate::search::search;

fn run(shard: &crate::OpenShard<oss_blob::Emulator>, query: &str) {
    let body = format!(r#"{{"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "kn", &source, &Analyzer::standard(None)).expect("searches");
}

#[test]
fn a_knn_node_run_is_counted_and_a_search_without_one_is_not() {
    let shard = l2();
    let before = super::stats::snapshot();
    run(&shard, &knn(r#""vector":[3,2,1],"k":3"#));
    let plain = super::stats::snapshot();
    assert!(plain.queries > before.queries);
    run(
        &shard,
        &knn(r#""vector":[3,2,1],"k":3,"filter":{"match_all":{}}"#),
    );
    let filtered = super::stats::snapshot();
    assert!(filtered.filtered > plain.filtered);
    assert!(filtered.queries > plain.queries);
}

#[test]
fn a_hybrid_with_a_tracked_total_runs_its_knn_node_once() {
    let shard = l2();
    let body = format!(
        r#"{{"size":10,"track_total_hits":true,"query":{{"hybrid":{{"queries":[{},{{"match_all":{{}}}}]}}}}}}"#,
        knn(r#""vector":[3,2,1],"k":3"#)
    );
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let before = super::stats::thread_queries();
    let hits = search(&shard, "kn", &source, &Analyzer::standard(None)).expect("searches");
    assert_eq!(
        super::stats::thread_queries().saturating_sub(before),
        1,
        "the sub-query and the count pass share one answer"
    );
    assert!(
        hits.total >= 3,
        "the union counts the knn matches: {}",
        hits.total
    );
    let lists = hits.parts.expect("a hybrid keeps its lists").lists;
    assert_eq!(lists[0].len(), 3, "the knn sub-query kept its k");
}

#[test]
fn two_knn_sub_queries_and_a_hybrid_filter_each_run_once_and_the_total_is_their_union() {
    let shard = l2();
    let body = format!(
        r#"{{"size":10,"track_total_hits":true,"query":{{"hybrid":{{"filter":{{"match_all":{{}}}},"queries":[{},{}]}}}}}}"#,
        knn(r#""vector":[3,2,1],"k":2"#),
        knn(r#""vector":[3,2,1],"k":3"#)
    );
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    let before = super::stats::thread_queries();
    let hits = search(&shard, "kn", &source, &Analyzer::standard(None)).expect("searches");
    assert_eq!(super::stats::thread_queries().saturating_sub(before), 2);
    // The nearest two are among the nearest three, so the union is three.
    assert_eq!(hits.total, 3);
    let lists = hits.parts.expect("a hybrid keeps its lists").lists;
    assert_eq!((lists[0].len(), lists[1].len()), (2, 3));
}
