//! The `script_score` query's parser; compiled only under `#[cfg(test)]`.

use super::function_score::Function;
use super::knn::Mode;
use super::*;
use crate::dsl::parse_chunks;
use crate::failure::Failure;
use lucene_engine::function_score::Combine;

fn more(body: &str) -> More {
    match parse_chunks([format!(r#"{{"query":{body}}}"#).as_bytes()]).map(|s| s.query) {
        Ok(Some(Query::More(m))) => *m,
        other => panic!("parsed {other:?}"),
    }
}

fn failure(body: &str) -> Failure {
    match parse_chunks([format!(r#"{{"query":{body}}}"#).as_bytes()]) {
        Err(e) => e.into_failure(),
        Ok(s) => panic!("parsed {s:?}"),
    }
}

const EXPR: &str = r#"{"source":"_score * 2","lang":"expression"}"#;
const KNN: &str = r#"{"source":"knn_score","lang":"knn","params":{"field":"v","query_value":[1,0,0],"space_type":"l2"}}"#;

#[test]
fn an_expression_script_replaces_the_query_score() {
    let q = format!(
        r#"{{"script_score":{{"query":{{"match_all":{{}}}},"script":{EXPR},"boost":2,"min_score":0.5}}}}"#
    );
    let More::FunctionScore(f, boost) = more(&q) else {
        panic!("not a function score");
    };
    assert_eq!(boost, 2.0);
    assert_eq!(f.boost_mode, Combine::Replace);
    assert_eq!(f.min_score, Some(0.5));
    assert!(f.query.is_some());
    assert!(matches!(
        f.functions.as_slice(),
        [e] if matches!(e.function, Some(Function::Script(_)))
    ));
}

#[test]
fn a_knn_script_is_an_exact_radial_search_over_the_query() {
    let q = format!(r#"{{"script_score":{{"query":{{"match_all":{{}}}},"script":{KNN}}}}}"#);
    let More::Knn(k) = more(&q) else {
        panic!("not a knn query");
    };
    assert_eq!(k.field, "v");
    assert_eq!(k.vector, vec![1.0, 0.0, 0.0]);
    assert_eq!(k.mode, Mode::MinScore(0.0));
    assert!(k.filter.is_some());
    assert_eq!(
        k.script_space,
        Some(crate::dsl::queries::knn::ScriptSpace::L2)
    );
}

#[test]
fn query_and_script_are_required_and_unknown_keys_refused() {
    let no_query = failure(&format!(r#"{{"script_score":{{"script":{EXPR}}}}}"#));
    assert_eq!(no_query.reason, "[script_score] requires a [query]");
    let no_script = failure(r#"{"script_score":{"query":{"match_all":{}}}}"#);
    assert_eq!(no_script.reason, "[script_score] requires a [script]");
    let unknown = failure(&format!(
        r#"{{"script_score":{{"query":{{"match_all":{{}}}},"script":{EXPR},"nope":1}}}}"#
    ));
    assert_eq!(unknown.reason, "[script_score] unknown field [nope]");
}

#[test]
fn a_knn_script_outside_what_is_recorded_is_refused() {
    let with = |script: &str, rest: &str| {
        failure(&format!(
            r#"{{"script_score":{{"query":{{"match_all":{{}}}},"script":{script}{rest}}}}}"#
        ))
        .reason
    };
    let hamming = KNN.replace("\"l2\"", "\"hamming\"");
    assert!(with(&hamming, "").contains("space_type"));
    assert!(with(KNN, r#","min_score":0.1"#).contains("min_score"));
    let missing = KNN.replace(r#""field":"v","#, "");
    assert!(with(&missing, "").contains("[field]"));
    let bad = KNN.replace("[1,0,0]", "[1,\"a\"]");
    assert!(with(&bad, "").contains("query_value"));
}
