//! docs/specs/query-percolate AC-2 and docs/specs/query-percolate-extract
//! AC-5: the writer's check of a stored query, and what it extracts.

use oss_doc::document::{Extracted, PercolatorAnalyzer};
use oss_doc::mapping::{Mapping, MappingError};

use super::QueryCheck;

const MAPPING: &str = r#"{"properties":{"query":{"type":"percolator"},"k":{"type":"keyword"},"n":{"type":"long"},"d":{"type":"date"},"t":{"type":"text"}}}"#;

fn check(query: &str) -> Result<Extracted, MappingError> {
    let m = Mapping::from_descriptor(Some(MAPPING)).expect("mapping");
    QueryCheck::default().analyze(&m, "query", query)
}

fn refusal(query: &str) -> (&'static str, String) {
    let e = check(query).unwrap_err();
    (e.ty, e.reason)
}

#[test]
fn a_query_the_reader_builds_is_accepted() {
    for q in [
        r#"{"term":{"k":"x"}}"#,
        r#"{"bool":{"must":[{"match":{"k":"x"}}],"filter":{"range":{"n":{"gte":3}}}}}"#,
        r#"{"range":{"d":{"gte":"now-1d"}}}"#,
        r#"{"match_all":{}}"#,
        // Java resolves these lookups without failing.
        r#"{"exists":{"field":"mi*"}}"#,
        r#"{"multi_match":{"query":"x","fields":["mi*"]}}"#,
        r#"{"term":{"_id":"1"}}"#,
    ] {
        assert!(check(q).is_ok(), "{q}");
    }
}

#[test]
fn a_refused_query_carries_the_reader_s_exception() {
    let (ty, reason) = refusal(r#"{"bad":{}}"#);
    assert_eq!(ty, "parsing_exception");
    assert!(reason.contains("unknown query [bad]"), "{reason}");
    let (ty, reason) = refusal(r#"{"term":{"n":"abc"}}"#);
    assert_eq!(ty, "number_format_exception", "{reason}");
    // A query that reads another document is refused, so verifying it from
    // `_source` never reads one.
    let (_, reason) = refusal(r#"{"terms":{"k":{"index":"other","id":"1","path":"tags"}}}"#);
    assert!(reason.contains("lookup"), "{reason}");
    let (_, reason) = refusal(r#"{"wrapper":{"query":"e30="}}"#);
    assert!(reason.contains("wrapper"), "{reason}");
    let (ty, _) = refusal(r#"[]"#);
    assert_eq!(ty, "parsing_exception");
}

#[test]
fn the_reader_mapping_is_parsed_once_for_a_run_of_documents() {
    let m = Mapping::from_descriptor(Some(MAPPING)).expect("mapping");
    let check = QueryCheck::default();
    let first = check.reader_mapping(&m).expect("first");
    let again = check.reader_mapping(&m).expect("again");
    assert!(std::sync::Arc::ptr_eq(&first, &again));
    let grown = Mapping::from_descriptor(Some(r#"{"properties":{"query":{"type":"percolator"}}}"#))
        .expect("m");
    let other = check.reader_mapping(&grown).expect("other");
    assert!(!std::sync::Arc::ptr_eq(&first, &other));
}

#[test]
fn a_query_over_a_field_an_extension_analyses_is_accepted() {
    // The writer runs no analyzer extension; the reader verifies the query
    // from `_source` with the field's own module.
    let m = Mapping::from_descriptor_pinned(Some(
        r#"{"properties":{"query":{"type":"percolator"},"t":{"type":"text","analyzer":"ext_a"}}}"#,
    ))
    .expect("mapping");
    let check = QueryCheck::default();
    // Its tokens are not known here, so the query is unknown.
    assert_eq!(
        check.analyze(&m, "query", r#"{"match":{"t":"some words"}}"#),
        Ok(Extracted::Unknown)
    );
    assert_eq!(
        check.analyze(
            &m,
            "query",
            r#"{"intervals":{"t":{"match":{"query":"a b"}}}}"#
        ),
        Ok(Extracted::Unknown)
    );
    let (ty, _) = {
        let e = check
            .analyze(&m, "query", r#"{"match":{"t":{"query":"x","bad":1}}}"#)
            .unwrap_err();
        (e.ty, e.reason)
    };
    assert_eq!(ty, "parsing_exception");
}

#[test]
fn has_child_and_has_parent_are_refused_wherever_java_looks() {
    let child = r#"{"has_child":{"type":"c","query":{"match_all":{}}}}"#;
    let parent = r#"{"has_parent":{"parent_type":"p","query":{"match_all":{}}}}"#;
    for (inner, name) in [(child, "has_child"), (parent, "has_parent")] {
        for q in [
            inner.to_owned(),
            format!(r#"{{"bool":{{"should":[{{"term":{{"k":"x"}}}},{inner}]}}}}"#),
            format!(r#"{{"bool":{{"must_not":{inner}}}}}"#),
            format!(r#"{{"constant_score":{{"filter":{inner}}}}}"#),
            format!(r#"{{"function_score":{{"query":{inner}}}}}"#),
            format!(
                r#"{{"boosting":{{"positive":{{"match_all":{{}}}},"negative":{inner},"negative_boost":0.5}}}}"#
            ),
            format!(r#"{{"dis_max":{{"queries":[{inner}]}}}}"#),
        ] {
            assert_eq!(
                refusal(&q),
                (
                    "illegal_argument_exception",
                    format!("the [{name}] query is unsupported inside a percolator query")
                ),
                "{q}"
            );
        }
    }
}

#[test]
fn a_field_the_mapping_lacks_is_refused_unless_mapped_as_text() {
    for q in [
        r#"{"term":{"missing":"x"}}"#,
        r#"{"match":{"missing":"x"}}"#,
        r#"{"range":{"missing":{"gte":3}}}"#,
        r#"{"bool":{"filter":[{"term":{"k":"x"}},{"terms":{"missing":["x"]}}]}}"#,
        r#"{"exists":{"field":"missing"}}"#,
    ] {
        assert_eq!(
            refusal(q),
            (
                "query_shard_exception",
                "No field mapping can be found for the field with name [missing]".to_owned()
            ),
            "{q}"
        );
        let m = Mapping::from_descriptor(Some(MAPPING)).expect("mapping");
        let as_text = QueryCheck::mapping_unmapped_as_text(true).analyze(&m, "query", q);
        // Built over a field the mapping may map otherwise later; a range
        // is a text field's term range.
        assert_eq!(as_text, Ok(Extracted::Unknown), "{q}");
    }
}

#[test]
fn a_stored_script_by_id_is_refused_wherever_it_appears() {
    for q in [
        r#"{"script":{"script":{"id":"s"}}}"#,
        r#"{"script_score":{"query":{"match_all":{}},"script":{"id":"s"}}}"#,
        r#"{"function_score":{"functions":[{"script_score":{"script":{"id":"s"}}}]}}"#,
        r#"{"terms_set":{"k":{"terms":["x"],"minimum_should_match_script":{"id":"s"}}}}"#,
        r#"{"bool":{"filter":{"script":{"script":{"id":"s"}}}}}"#,
    ] {
        let (ty, reason) = refusal(q);
        assert_eq!(ty, "illegal_argument_exception", "{q}");
        assert!(reason.contains("stored script [s]"), "{q}: {reason}");
    }
    // A param named `id` is not a stored script's.
    let q = r#"{"script_score":{"query":{"match_all":{}},"script":{"source":"1","lang":"expression","params":{"id":1}}}}"#;
    assert!(check(q).is_ok());
    // A field named `script` is not a script.
    let m = Mapping::from_descriptor(Some(
        r#"{"properties":{"query":{"type":"percolator"},"script":{"type":"keyword"}}}"#,
    ))
    .expect("mapping");
    assert!(
        QueryCheck::default()
            .analyze(&m, "query", r#"{"term":{"script":{"value":"x"}}}"#)
            .is_ok()
    );
}

#[test]
fn the_text_mode_is_read_from_flat_or_nested_settings() {
    use super::maps_unmapped_as_text as reads;
    assert!(reads(
        br#"{"index.percolator.map_unmapped_fields_as_text":"true"}"#
    ));
    assert!(reads(
        br#"{"index":{"percolator":{"map_unmapped_fields_as_text":true}}}"#
    ));
    assert!(!reads(
        br#"{"index.percolator.map_unmapped_fields_as_text":"false"}"#
    ));
    assert!(!reads(
        br#"{"index":{"percolator":{"map_unmapped_fields_as_text":false}}}"#
    ));
    assert!(!reads(br#"{"index.number_of_shards":"1"}"#));
    assert!(!reads(b"not json"));
}

/// A result to narrow by, of `terms` as `(field, value)`.
fn narrowed(terms: &[(&str, &str)], verified: bool, match_all: bool, msm: i64) -> Extracted {
    Extracted::Narrowed {
        terms: terms
            .iter()
            .map(|(f, v)| ((*f).to_owned(), v.as_bytes().to_vec()))
            .collect(),
        verified,
        match_all,
        msm,
    }
}

#[test]
fn a_stored_query_is_extracted_as_java_extracts_it() {
    for (q, want) in [
        (
            r#"{"term":{"k":"x"}}"#,
            narrowed(&[("k", "x")], true, false, 1),
        ),
        (
            r#"{"bool":{"must":[{"term":{"k":"x"}},{"term":{"k":"y"}}]}}"#,
            narrowed(&[("k", "x"), ("k", "y")], true, false, 2),
        ),
        (
            r#"{"match_phrase":{"t":"a b"}}"#,
            narrowed(&[("t", "a"), ("t", "b")], false, false, 2),
        ),
        (r#"{"match_all":{}}"#, narrowed(&[], true, true, 0)),
        (r#"{"match_none":{}}"#, narrowed(&[], true, false, 0)),
        (r#"{"range":{"n":{"gte":3}}}"#, Extracted::Unknown),
        // It reads the time, so it may build differently when verified.
        (
            r#"{"bool":{"filter":[{"term":{"k":"x"}},{"range":{"d":{"gte":"now-1d"}}}]}}"#,
            Extracted::Unknown,
        ),
    ] {
        assert_eq!(check(q), Ok(want), "{q}");
    }
    // A range beside a term narrows on the term, unverified.
    assert_eq!(
        check(r#"{"bool":{"filter":[{"term":{"k":"x"}},{"range":{"n":{"gte":3}}}]}}"#),
        Ok(narrowed(&[("k", "x")], false, false, 1))
    );
}

#[test]
fn a_query_on_a_field_the_index_analyzes_is_extracted_with_that_analyzer() {
    use std::sync::Arc;
    let registry = oss_doc::lucene::custom::Registry::from_settings(&[
        (
            "index.analysis.analyzer.folding.tokenizer".to_owned(),
            vec!["whitespace".to_owned()],
        ),
        (
            "index.analysis.analyzer.folding.filter".to_owned(),
            vec!["lowercase".to_owned()],
        ),
    ])
    .expect("registry");
    let mapping = r#"{"properties":{"query":{"type":"percolator"},"t":{"type":"text","analyzer":"folding"}}}"#;
    let m = Mapping::from_descriptor(Some(mapping)).expect("mapping");
    let query = r#"{"match":{"t":"CAFE Bar"}}"#;
    // Without the index's analyzers the field cannot be read.
    assert!(QueryCheck::default().analyze(&m, "query", query).is_err());
    let check = QueryCheck::default().with_analysis(Some(Arc::new(registry)));
    let Extracted::Narrowed { mut terms, .. } = check.analyze(&m, "query", query).expect("checked")
    else {
        panic!("narrowed");
    };
    terms.sort();
    assert_eq!(
        terms,
        [
            ("t".to_owned(), b"bar".to_vec()),
            ("t".to_owned(), b"cafe".to_vec())
        ]
    );
}
