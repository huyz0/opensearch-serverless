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

mod script {
    use lucene_analysis::Analyzer;

    use super::super::tests::{best, l2};
    use crate::dsl::parse_chunks;
    use crate::search::search;

    fn run(query: &str) -> crate::search::Hits {
        let shard = l2();
        let body = format!(r#"{{"query":{query},"size":100}}"#);
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        search(&shard, "kn", &source, &Analyzer::standard(None)).expect("searches")
    }

    fn knn_script(space: &str, filter: &str) -> String {
        format!(
            r#"{{"script_score":{{"query":{filter},"script":{{"source":"knn_score","lang":"knn","params":{{"field":"v","query_value":[3,2,1],"space_type":"{space}"}}}}}}}}"#
        )
    }

    #[test]
    fn a_knn_script_scores_every_document_with_a_vector_exactly() {
        let before = super::super::stats::thread_queries();
        let hits = run(&knn_script("l2", r#"{"match_all":{}}"#));
        assert_eq!(super::super::stats::thread_queries(), before);
        let scores: Vec<f32> = hits.hits.iter().filter_map(|h| h.score).collect();
        assert!(!scores.is_empty());
        assert_eq!(scores, best([3.0, 2.0, 1.0], scores.len(), |_| true));
        // Every document that has a vector is scored, not the best few.
        assert_eq!(scores.len(), best([3.0, 2.0, 1.0], 1000, |_| true).len());
    }

    #[test]
    fn a_knn_script_scores_only_the_documents_the_query_matches() {
        let all = run(&knn_script("l2", r#"{"match_all":{}}"#));
        let some = run(&knn_script("l2", r#"{"term":{"tag":"t3"}}"#));
        assert!(!some.hits.is_empty() && some.hits.len() < all.hits.len());
    }

    #[test]
    fn an_l2_script_over_a_field_in_another_space_is_refused() {
        use lucene_codecs::field_infos::VectorSimilarityFunction;
        let shard = super::super::tests::shard(VectorSimilarityFunction::Cosine);
        let body = format!(r#"{{"query":{}}}"#, knn_script("l2", r#"{"match_all":{}}"#));
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        let e = search(&shard, "kn", &source, &Analyzer::standard(None)).expect_err("refused");
        assert!(
            e.failure.reason.contains("is not the space of [v]"),
            "{}",
            e.failure.reason
        );
    }

    #[test]
    fn an_expression_script_score_equals_function_score_that_replaces() {
        let script = r#"{"source":"_score * 2 + 1","lang":"expression"}"#;
        let a = run(&format!(
            r#"{{"script_score":{{"query":{{"term":{{"tag":"t3"}}}},"script":{script},"boost":3}}}}"#
        ));
        let b = run(&format!(
            r#"{{"function_score":{{"query":{{"term":{{"tag":"t3"}}}},"script_score":{{"script":{script}}},"boost_mode":"replace","boost":3}}}}"#
        ));
        assert!(!a.hits.is_empty());
        let key = |h: &crate::search::Hits| -> Vec<(i32, Option<u32>)> {
            h.hits
                .iter()
                .map(|h| (h.doc, h.score.map(f32::to_bits)))
                .collect()
        };
        assert_eq!(key(&a), key(&b));
    }
}
