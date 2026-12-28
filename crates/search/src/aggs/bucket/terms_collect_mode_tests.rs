//! `collect_mode` of `terms` and `multi_terms`, read and checked.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use crate::dsl::parse_chunks;

// docs/specs/terms-collect-mode AC-1, AC-2
#[test]
fn a_collect_mode_is_read_and_checked_as_java_reads_it() {
    for mode in ["depth_first", "breadth_first"] {
        let body =
            format!(r#"{{"aggs":{{"t":{{"terms":{{"field":"n","collect_mode":"{mode}"}}}}}}}}"#);
        parse_chunks([body.as_bytes()]).expect(mode);
        let multi = format!(
            r#"{{"aggs":{{"m":{{"multi_terms":{{"terms":[{{"field":"tag"}},{{"field":"n"}}],"collect_mode":"{mode}"}}}}}}}}"#
        );
        parse_chunks([multi.as_bytes()]).expect(mode);
    }
    for (value, expected) in [
        (r#""depth""#, "no [collect_mode] found for value [depth]"),
        (
            r#""DEPTH_FIRST""#,
            "no [collect_mode] found for value [DEPTH_FIRST]",
        ),
        (
            "1",
            "[terms] collect_mode doesn't support values of type: VALUE_NUMBER",
        ),
    ] {
        let body =
            format!(r#"{{"aggs":{{"t":{{"terms":{{"field":"n","collect_mode":{value}}}}}}}}}"#);
        let f = parse_chunks([body.as_bytes()])
            .expect_err("refused")
            .into_failure();
        let all = format!("{f:?}");
        assert!(all.contains(expected), "{value}: {all}");
    }
}
