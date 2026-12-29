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
    fn a_knn_script_keeps_what_scores_at_least_its_min_score_once_boosted() {
        let script = knn_script("l2", r#"{"match_all":{}}"#);
        let boosted = |rest: &str| {
            let query = script.replacen(r#""query":"#, &format!(r#"{rest}"query":"#), 1);
            run(&query)
        };
        let all: Vec<f32> = boosted(r#""boost":2,"#)
            .hits
            .iter()
            .filter_map(|h| h.score)
            .collect();
        let floor = all[all.len() / 2];
        let kept = boosted(&format!(r#""boost":2,"min_score":{floor},"#));
        let scores: Vec<f32> = kept.hits.iter().filter_map(|h| h.score).collect();
        let want: Vec<f32> = all.iter().copied().filter(|s| *s >= floor).collect();
        assert_eq!(scores, want);
        assert!(want.len() < all.len() && !want.is_empty());
        // Unboosted, the same floor keeps fewer.
        let unboosted = boosted(&format!(r#""min_score":{floor},"#));
        assert!(unboosted.hits.len() < want.len());
    }

    #[test]
    fn a_knn_script_floors_the_score_its_enclosing_boosts_give() {
        let script = |rest: &str| {
            knn_script("l2", r#"{"match_all":{}}"#).replacen(
                r#""query":"#,
                &format!(r#"{rest}"query":"#),
                1,
            )
        };
        let base: Vec<f32> = run(&script(""))
            .hits
            .iter()
            .filter_map(|h| h.score)
            .collect();
        let mid = base[base.len() / 2];
        let at_least =
            |floor: f32, boost: f32| base.iter().filter(|s| **s * boost >= floor).count();
        // An enclosing bool's boost counts, as Java's weight boost does.
        let floor = mid * 2.0;
        let outer = run(&format!(
            r#"{{"bool":{{"boost":2,"must":[{}]}}}}"#,
            script(&format!(r#""min_score":{floor},"#))
        ));
        assert_eq!(outer.hits.len(), at_least(floor, 2.0));
        assert!(outer.hits.len() < base.len());
        // Clauses apart only by boost floor the boost they sum to.
        let b1 = script(&format!(r#""min_score":{mid},"#));
        let b4 = script(&format!(r#""boost":4,"min_score":{mid},"#));
        let must = |a: &str, b: &str| {
            run(&format!(r#"{{"bool":{{"must":[{a},{b}]}}}}"#))
                .hits
                .len()
        };
        // Lucene sums the boosts of a repeated must clause, as Java's
        // BooleanQuery rewrite does, so both orders floor the score at 1 + 4.
        assert_eq!(must(&b1, &b4), at_least(mid, 5.0));
        assert_eq!(must(&b4, &b1), at_least(mid, 5.0));
        assert_eq!(must(&b1, &b1), at_least(mid, 2.0));
        assert!(at_least(mid, 2.0) < at_least(mid, 5.0));
        // A floor above 1, reached only once boosted.
        let high = run(&script(r#""boost":100,"min_score":1.5,"#));
        assert_eq!(high.hits.len(), at_least(1.5, 100.0));
        assert!(!high.hits.is_empty());
        // A filter drops the script's own boost, as Java's constant score
        // rewrite does; a must_not floors with the bool's.
        let filter = run(&format!(r#"{{"bool":{{"filter":[{b4}]}}}}"#));
        assert_eq!(filter.hits.len(), at_least(mid, 1.0));
        let not = run(&format!(
            r#"{{"bool":{{"boost":2,"must":[{{"match_all":{{}}}}],"must_not":[{b1}]}}}}"#
        ));
        let docs = run(r#"{"match_all":{}}"#).hits.len();
        assert_eq!(not.hits.len(), docs - at_least(mid, 2.0));
        // A NaN floor keeps nothing.
        assert!(run(&script(r#""min_score":"NaN","#)).hits.is_empty());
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
