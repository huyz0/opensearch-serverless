//! The stock clear-cache recording, replayed through the assembled REST node.

use super::*;

#[test]
fn an_assembled_node_answers_the_stock_post_clear_cache_fixture() {
    let fixtures = load_dir(&root().join("compat/knn-options")).expect("fixtures load");
    let mut fixture = fixtures
        .into_iter()
        .map(|(_, f)| f)
        .find(|f| {
            f.steps
                .iter()
                .any(|s| s.name == "clear_cache missing index")
        })
        .expect("stock admin fixture");
    fixture.steps.retain(|s| {
        matches!(
            s.name.as_str(),
            "create" | "bulk" | "warmup" | "clear_cache" | "clear_cache missing index"
        )
    });
    assert_eq!(fixture.steps.len(), 5);
    let failed = replay_with(fixture, true);
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}
