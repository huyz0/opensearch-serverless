//! The hybrid query fixtures against an assembled node with search pipelines on.

use oss_compat::{Fixture, load_dir};

use super::{replay_geo, root, support};

#[test]
fn an_assembled_node_answers_every_hybrid_fixture_as_the_stock_plugin_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/hybrid"))
        .expect("fixtures load")
        .into_iter()
        .filter(|(_, f)| {
            f.name.starts_with("hybrid query,") && f.name != "hybrid query, no pipeline"
        })
        .map(|(_, f)| f)
        .map(|mut f| {
            support::normalise_columns(&mut f);
            f
        })
        .collect();
    assert_eq!(
        fixtures.len(),
        19,
        "one shard, three shards, filtered knn, refusals, RRF on one shard, on three, and its configuration, aggregations, post_filter, min_score, highlight and sort, each on one shard and on three, collapse and explain on one shard"
    );
    let failed: Vec<String> = fixtures
        .into_iter()
        .flat_map(|f| replay_geo(f, true, false, false, false))
        .collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
