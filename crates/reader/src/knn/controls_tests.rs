//! Candidate reservations mirror the prepared query placement.

use crate::dsl::parse_chunks;
use serde_json::json;

// docs/specs/knn-hnsw-controls AC-3
#[test]
fn hybrid_narrowing_counts_each_prepared_filter_and_skips_direct_knn_filter_scope() {
    let shard = super::tests::l2();
    let knn = json!({"knn":{"v":{"vector":[0,0,0],"k":1,"method_parameters":{"ef_search":10000}}}});
    let parsed = |body: serde_json::Value| {
        // ALLOC: fixed fixture query under 2 KiB.
        let text = body.to_string();
        parse_chunks([text.as_bytes()]).unwrap()
    };
    let plain = parsed(json!({"query":knn}));
    let once = super::controls::reserved(&plain, &shard);
    assert!(once > 0);
    let hybrid = parsed(
        json!({"query":{"hybrid":{"queries":[{"match_all":{}},{"match_none":{}}],"filter":knn}}}),
    );
    assert_eq!(super::controls::reserved(&hybrid, &shard), once * 2);
    // The direct k-NN subquery embeds its shared filter in knn.filter,
    // where a nested top-k is explicitly refused rather than prepared.
    let direct =
        parsed(json!({"query":{"hybrid":{"queries":[knn,{"match_none":{}}],"filter":knn}}}));
    assert_eq!(super::controls::reserved(&direct, &shard), once * 2);
}
