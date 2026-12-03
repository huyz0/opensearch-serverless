//! docs/specs/query-percolate AC-2: the writer's check of a stored query.

use oss_doc::document::PercolatorAnalyzer;
use oss_doc::mapping::{Mapping, MappingError};

use super::QueryCheck;

const MAPPING: &str = r#"{"properties":{"query":{"type":"percolator"},"k":{"type":"keyword"},"n":{"type":"long"},"d":{"type":"date"}}}"#;

fn check(query: &str) -> Result<(), MappingError> {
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
        assert_eq!(check(q), Ok(()), "{q}");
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
    assert_eq!(
        check.analyze(&m, "query", r#"{"match":{"t":"some words"}}"#),
        Ok(())
    );
    assert_eq!(
        check.analyze(
            &m,
            "query",
            r#"{"intervals":{"t":{"match":{"query":"a b"}}}}"#
        ),
        Ok(())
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
        if q.contains("range") {
            // A text field's range, which this reader does not serve yet.
            assert!(as_text.is_err_and(|e| e.reason.contains("string field [missing]")));
        } else {
            assert_eq!(as_text, Ok(()), "{q}");
        }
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
    assert_eq!(check(q), Ok(()));
    // A field named `script` is not a script.
    let m = Mapping::from_descriptor(Some(
        r#"{"properties":{"query":{"type":"percolator"},"script":{"type":"keyword"}}}"#,
    ))
    .expect("mapping");
    assert_eq!(
        QueryCheck::default().analyze(&m, "query", r#"{"term":{"script":{"value":"x"}}}"#),
        Ok(())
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
