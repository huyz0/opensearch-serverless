//! `method_parameters`, `rescore` and `expand_nested_docs` over a real shard;
//! compiled only under `#[cfg(test)]`.

use lucene_analysis::Analyzer;

use super::tests::l2;
use crate::dsl::parse_chunks;
use crate::search::{Hits, ShardError, search};

fn run(params: &str) -> Result<Hits, ShardError> {
    let shard = l2();
    let body = format!(r#"{{"query":{{"knn":{{"v":{{"vector":[1,2,3],{params}}}}}}},"size":100}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(&shard, "kn", &source, &Analyzer::standard(None))
}

fn ids(h: &Hits) -> Vec<(i32, Option<u32>)> {
    h.hits
        .iter()
        .map(|h| (h.doc, h.score.map(f32::to_bits)))
        .collect()
}

fn reason(params: &str) -> String {
    let e = run(params).expect_err("refused");
    assert_eq!(e.status, 400);
    assert_eq!(e.failure.kind, "query_shard_exception");
    e.failure.reason
}

#[test]
fn small_fixture_controls_keep_the_expected_ids_and_scores() {
    let plain = ids(&run(r#""k":3"#).expect("ok"));
    assert_eq!(plain.len(), 3);
    for extra in [
        r#""method_parameters":{"ef_search":1}"#,
        r#""method_parameters":{"ef_search":10}"#,
        r#""rescore":true"#,
        r#""rescore":{"oversample_factor":2}"#,
        r#""expand_nested_docs":false"#,
    ] {
        let got = run(&format!(r#""k":3,{extra}"#)).expect("ok");
        assert_eq!(ids(&got), plain, "{extra}");
    }
    let radial = run(r#""max_distance":64"#).expect("plain radial");
    let expected: Vec<_> = super::tests::best([1.0, 2.0, 3.0], 40, |_| true)
        .into_iter()
        .filter(|score| *score >= 1.0 / 65.0)
        .collect();
    assert!(!expected.is_empty());
    assert_eq!(
        radial
            .hits
            .iter()
            .map(|hit| hit.score.unwrap())
            .collect::<Vec<_>>(),
        expected
    );
    for rescore in ["true", "false", "{}", r#"{"oversample_factor":2}"#] {
        assert!(
            reason(&format!(r#""max_distance":1.5,"rescore":{rescore}"#))
                .contains("radial traversal are not query-controlled")
        );
    }
}

#[test]
fn a_parameter_the_combination_lacks_is_a_query_shard_failure() {
    assert_eq!(
        reason(r#""k":3,"method_parameters":{"nprobes":2}"#),
        "failed to create query: Parameters not valid for [LUCENE]:[hnsw]:[k] combination: \
         [Validation Failed: 1: Unknown parameter 'nprobes' found;]"
    );
    assert_eq!(
        reason(r#""min_score":0.3,"method_parameters":{"ef_search":10}"#),
        "failed to create query: Parameters not valid for [LUCENE]:[hnsw]:[min_score] combination: \
         [Validation Failed: 1: Unknown parameter 'ef_search' found;]"
    );
    assert!(
        reason(r#""max_distance":1.5,"method_parameters":{"ef_search":10}"#)
            .contains("[max_distance]")
    );
}

#[test]
fn expand_nested_docs_on_a_flat_field_fails_as_the_plugin_does() {
    assert_eq!(
        reason(r#""k":3,"expand_nested_docs":true"#),
        "failed to create query: Invalid value provided for the [expand_nested_docs] field. \
         [expand_nested_docs] is only supported with a nested field."
    );
}
