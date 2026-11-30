//! The engine a field names and the explanation of a Faiss hit; compiled
//! only under `#[cfg(test)]`.

#[test]
fn an_engine_is_read_from_the_method_and_defaults_to_lucene() {
    use crate::mapping::{Engine, Mapping};
    let m = Mapping::from_json(
        r#"{"properties":{"a":{"type":"knn_vector","dimension":2,"method":{"engine":"faiss","name":"hnsw"}},
        "b":{"type":"knn_vector","dimension":2,"method":{"engine":"lucene"}},
        "c":{"type":"knn_vector","dimension":2}}}"#,
    )
    .expect("mapping");
    let engine = |f: &str| m.get(f).and_then(|f| f.knn).map(|k| k.engine);
    assert_eq!(engine("a"), Some(Engine::Faiss));
    assert_eq!(engine("b"), Some(Engine::Lucene));
    assert_eq!(engine("c"), Some(Engine::Lucene));
    assert_eq!(
        (Engine::Faiss.name(), Engine::Lucene.name()),
        ("FAISS", "LUCENE")
    );
}

#[test]
fn the_explained_distance_is_the_short_one_that_scores_the_same() {
    for d in [0.0_f32, 1.0, 2.0, 3.0, 9.0, 0.5, 12.0] {
        let e = super::explain::explain(1.0 / (1.0 + d));
        assert_eq!(e.details[0].details[0].value, d, "{d}");
    }
}
