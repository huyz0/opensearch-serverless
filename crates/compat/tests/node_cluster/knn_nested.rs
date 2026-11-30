//! The nested k-NN fixture against an assembled node.

use oss_compat::Fixture;

use super::{load_dir, replay_full, root};

#[test]
fn an_assembled_node_answers_the_nested_knn_fixture_as_the_stock_plugin_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/knn-options"))
        .expect("fixtures load")
        .into_iter()
        .filter(|(_, f)| f.name.starts_with("knn over nested vector fields"))
        .map(|(_, f)| f)
        .map(|mut f| {
            super::support::normalise_columns(&mut f);
            f
        })
        .collect();
    assert_eq!(fixtures.len(), 1, "the nested vector fixture");
    let failed: Vec<String> = fixtures
        .into_iter()
        .flat_map(|f| replay_full(f, true, false, true))
        .collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
