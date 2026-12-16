//! The stock `data_type: binary` recording, replayed through an assembled node.

use oss_compat::Fixture;

use super::{load_dir, replay_full, root};

// docs/specs/knn-binary-vectors AC-1 to AC-6
#[test]
fn an_assembled_node_answers_the_binary_vector_fixture_as_the_stock_plugin_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/knn-options"))
        .expect("fixtures load")
        .into_iter()
        .filter(|(_, f)| f.name == "knn binary vectors")
        .map(|(_, f)| f)
        .collect();
    assert_eq!(fixtures.len(), 1, "the binary vector fixture");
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
