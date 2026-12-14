//! Tests of `multi_match` with `fuzziness` and of `match` with `lenient`;
//! compiled only under `#[cfg(test)]` from `full_text_tests`.

use lucene_analysis::Analyzer;
use lucene_search::{BoostQuery, Clause, DisjunctionMaxQuery};

use super::{MAPPING, none, reason};
use crate::dsl::parse_chunks;
use crate::lucene_query::{QueryContext, build};
use crate::mapping::Mapping;

/// The query `body` builds, as a clause of its own.
fn one(body: &str) -> Clause {
    tried(body).expect("builds")
}

/// What building `body` gives.
fn tried(body: &str) -> Result<Clause, crate::failure::Failure> {
    tried_in(MAPPING, body)
}

/// What building `body` gives over the mapping `json`.
fn tried_in(json: &str, body: &str) -> Result<Clause, crate::failure::Failure> {
    let mapping = Mapping::from_json(json).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let source = parse_chunks([format!(r#"{{"query":{body}}}"#).as_bytes()]).expect("parses");
    build(source.query.as_ref().expect("a query"), &cx)
}

const FUZZY: &str =
    r#""fuzziness":1,"prefix_length":1,"max_expansions":7,"fuzzy_transpositions":false"#;

/// The `match` query of `field` with the same text and options.
fn matched(field: &str, extra: &str) -> Clause {
    one(&format!(
        r#"{{"match":{{"{field}":{{"query":"quikc brwn",{FUZZY}{extra}}}}}}}"#
    ))
}

fn boosted(c: Clause, boost: f32) -> Clause {
    Clause::Boost(Box::new(BoostQuery::new(c, boost)))
}

fn dis_max(queries: Vec<Clause>, tie_breaker: f32) -> Clause {
    Clause::DisjunctionMax(Box::new(DisjunctionMaxQuery::new(queries, tie_breaker)))
}

#[test]
fn a_fuzzy_multi_match_builds_each_field_as_a_fuzzy_match() {
    // The options reach each fuzzy query.
    let title = format!("{:?}", matched("title", ""));
    for option in [
        "max_edits: 1",
        "prefix_length: 1",
        "transpositions: false",
        "max_expansions: 7",
    ] {
        assert!(title.contains(option), "{option}: {title}");
    }
    // `best_fields`: each field's fuzzy match, its boost, tie breaker 0.
    assert_eq!(
        one(&format!(
            r#"{{"multi_match":{{"query":"quikc brwn","fields":["title","tag^2"],{FUZZY}}}}}"#
        )),
        dis_max(
            vec![matched("title", ""), boosted(matched("tag", ""), 2.0)],
            0.0
        )
    );
    // `most_fields` with `operator` and `minimum_should_match`: tie breaker 1.
    let and = r#","operator":"and","minimum_should_match":"1""#;
    assert_eq!(
        one(&format!(
            r#"{{"multi_match":{{"query":"quikc brwn","type":"most_fields","fields":["title","body"],{FUZZY}{and}}}}}"#
        )),
        dis_max(vec![matched("title", and), matched("body", and)], 1.0)
    );
    // One field: its fuzzy match alone.
    assert_eq!(
        one(&format!(
            r#"{{"multi_match":{{"query":"quikc brwn","fields":["title"],{FUZZY}}}}}"#
        )),
        matched("title", "")
    );
    // A field that takes no fuzzy query matches nothing under `lenient`.
    assert_eq!(
        one(&format!(
            r#"{{"multi_match":{{"query":"quikc brwn","fields":["title","year"],"lenient":true,{FUZZY}}}}}"#
        )),
        dis_max(vec![matched("title", ""), none()], 0.0)
    );
}

#[test]
fn a_fuzzy_multi_match_refuses_what_opensearch_refuses() {
    assert_eq!(
        reason(r#"{"multi_match":{"query":"a","fields":["title"],"prefix_length":-1}}"#),
        "No negative prefix length allowed."
    );
    // After the type's own refusal, as the builder checks it.
    assert_eq!(
        reason(
            r#"{"multi_match":{"query":"a","fields":["title"],"type":"phrase","fuzziness":1,"prefix_length":-1}}"#
        ),
        "Fuzziness not allowed for type [phrase]"
    );
    // A field that takes no fuzzy query is refused unless lenient.
    let numeric = super::built(
        r#"{"multi_match":{"query":"quikc","fields":["title","year"],"fuzziness":1}}"#,
    )
    .expect_err("refused");
    assert!(
        numeric
            .reason
            .contains("Can only use fuzzy queries on keyword and text fields"),
        "{numeric:?}"
    );
    // Without `fuzziness`, `prefix_length` changes nothing.
    assert_eq!(
        one(r#"{"multi_match":{"query":"quick","fields":["title"],"prefix_length":2}}"#),
        one(r#"{"multi_match":{"query":"quick","fields":["title"]}}"#)
    );
    for refused in [
        r#"{"multi_match":{"query":"a","fields":["title"],"fuzziness":1,"fuzzy_rewrite":"x"}}"#,
        r#"{"multi_match":{"query":"a","fields":["title"],"type":"bool_prefix","fuzziness":1}}"#,
    ] {
        assert!(
            reason(refused).ends_with("is not supported by this node yet"),
            "{refused}"
        );
    }
}

#[test]
fn a_lenient_match_matches_nothing_where_the_field_cannot_take_the_text() {
    let refused = |body: &str| tried(body).expect_err("refused").reason;
    // A number field that cannot read the text.
    assert_eq!(
        one(r#"{"match":{"year":{"query":"abc","lenient":true}}}"#),
        none()
    );
    assert_eq!(
        refused(r#"{"match":{"year":{"query":"abc"}}}"#),
        "For input string: \"abc\""
    );
    // A fuzzy query on a field that takes none.
    assert_eq!(
        one(r#"{"match":{"year":{"query":"12","fuzziness":1,"lenient":true}}}"#),
        none()
    );
    assert!(
        refused(r#"{"match":{"year":{"query":"12","fuzziness":1}}}"#)
            .contains("Can only use fuzzy queries on keyword and text fields")
    );
    // A geo field's exact search.
    assert_eq!(
        one(r#"{"match":{"geo":{"query":"1,2","lenient":true}}}"#),
        none()
    );
    // A field that can read it is matched as without `lenient`.
    for (lenient, plain) in [
        (
            r#"{"match":{"title":{"query":"quick fox","lenient":true}}}"#,
            r#"{"match":{"title":{"query":"quick fox"}}}"#,
        ),
        (
            r#"{"match":{"year":{"query":"12","lenient":true}}}"#,
            r#"{"match":{"year":"12"}}"#,
        ),
        (
            r#"{"match":{"tag":{"query":"Abc","lenient":false}}}"#,
            r#"{"match":{"tag":"Abc"}}"#,
        ),
    ] {
        assert_eq!(one(lenient), one(plain), "{lenient}");
    }
    // A text field's own failures, outside the term query, are not caught.
    assert_eq!(
        refused(r#"{"match":{"title":{"query":"a b","minimum_should_match":"x","lenient":true}}}"#),
        "For input string: \"x\""
    );
}

#[test]
fn a_lenient_match_keeps_the_refusals_it_does_not_cover() {
    // Refused while parsing, as `MatchQueryBuilder` refuses them, before `lenient` applies.
    assert_eq!(
        reason(
            r#"{"match":{"tag":{"query":"x","fuzziness":1,"prefix_length":-1,"lenient":true}}}"#
        ),
        "[match] requires prefix length to be non-negative."
    );
    assert_eq!(
        reason(r#"{"match":{"year":{"query":"x","max_expansions":0,"lenient":true}}}"#),
        "[match] requires maxExpansions to be positive."
    );
    // This node's own refusals stand.
    let hidden = r#"{"properties":{"hidden":{"type":"keyword","index":false}}}"#;
    let refused = tried_in(
        hidden,
        r#"{"match":{"hidden":{"query":"x","lenient":true}}}"#,
    )
    .expect_err("refused")
    .reason;
    assert!(
        refused.ends_with("is not supported by this node yet"),
        "{refused}"
    );
    // Without `lenient`, the geo field's exact search fails.
    assert!(
        tried(r#"{"match":{"geo":"1,2"}}"#)
            .expect_err("refused")
            .reason
            .starts_with("Geometry fields do not support exact searching")
    );
    // A keyword field is matched as without `lenient`, fuzzy or not.
    for (lenient, plain) in [
        (
            r#"{"match":{"tag":{"query":"Abc","lenient":true}}}"#,
            r#"{"match":{"tag":"Abc"}}"#,
        ),
        (
            r#"{"match":{"tag":{"query":"Abc","fuzziness":1,"lenient":"true"}}}"#,
            r#"{"match":{"tag":{"query":"Abc","fuzziness":1}}}"#,
        ),
    ] {
        assert_eq!(one(lenient), one(plain), "{lenient}");
    }
}
