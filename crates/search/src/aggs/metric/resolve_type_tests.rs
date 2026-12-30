//! `resolve` refusals by field type, and the formats it picks.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::resolve::Resolved;
use super::resolve_geo_tests::resolved_in;

const MAPPING: &str = r#"{"properties":{
    "n":{"type":"integer"},"d":{"type":"double"},"t":{"type":"date"},
    "ip":{"type":"ip"},"b":{"type":"boolean"},"w":{"type":"wildcard"},
    "k":{"type":"keyword"},"loc":{"type":"geo_point"},
    "loc_nodv":{"type":"geo_point","doc_values":false},
    "sf":{"type":"scaled_float"}}}"#;

fn outcome(agg: &str) -> String {
    match resolved_in(MAPPING, agg) {
        Ok(Resolved::Unmapped) => "unmapped".into(),
        Ok(Resolved::Numeric(format)) => format!("numeric {format:?}"),
        Ok(Resolved::Keyword) => "keyword".into(),
        Ok(Resolved::Queries) => "queries".into(),
        Ok(Resolved::Hits) => "hits".into(),
        Ok(Resolved::Composite(runs)) => format!("composite {runs}"),
        Ok(Resolved::Geo) => "geo".into(),
        Ok(Resolved::Grid) => "grid".into(),
        Err(reason) => reason,
    }
}

/// Each aggregation, on a field of each type it may or may not read: what
/// `resolve` makes of it, as OpenSearch registers the pair.
#[test]
fn each_aggregation_reads_only_the_field_types_it_is_registered_for() {
    for (agg, want) in [
        (
            r#"{"ip_range":{"field":"n","ranges":[{"to":"10.0.0.5"}]}}"#,
            "Field [n] of type [integer] is not supported for aggregation [ip_range]",
        ),
        (
            r#"{"ip_range":{"field":"loc","ranges":[{"to":"10.0.0.5"}]}}"#,
            "Field [loc] of type [geo_point] is not supported for aggregation [ip_range]",
        ),
        (
            r#"{"ip_range":{"field":"b","ranges":[{"to":"10.0.0.5"}]}}"#,
            "Field [b] of type [boolean] is not supported for aggregation [ip_range]",
        ),
        (
            r#"{"ip_range":{"field":"w","ranges":[{"to":"10.0.0.5"}]}}"#,
            "Field [w] of type [wildcard] is not supported for aggregation [ip_range]",
        ),
        (
            r#"{"ip_range":{"field":"ip","ranges":[{"to":"10.0.0.5"}]}}"#,
            "queries",
        ),
        (
            r#"{"geo_centroid":{"field":"n"}}"#,
            "Field [n] of type [integer] is not supported for aggregation [geo_centroid]",
        ),
        (
            r#"{"geo_bounds":{"field":"loc_nodv"}}"#,
            "Can't load fielddata on [loc_nodv] because fielddata is unsupported on fields of type [geo_point]. Use doc values instead.",
        ),
        (
            r#"{"geo_distance":{"field":"loc","origin":"0,0","ranges":[{"to":10}]}}"#,
            "numeric Raw",
        ),
        (r#"{"geohash_grid":{"field":"loc"}}"#, "grid"),
        (r#"{"geo_centroid":{"field":"loc"}}"#, "geo"),
        (
            r#"{"date_histogram":{"field":"d","calendar_interval":"day"}}"#,
            "Field [d] of type [double] is not supported for aggregation [date_histogram]",
        ),
        (
            r#"{"rare_terms":{"field":"d"}}"#,
            "[rare_terms] of the double field [d] is not supported by this node yet",
        ),
        (
            r#"{"significant_terms":{"field":"n"}}"#,
            "[significant_terms] of the integer field [n] is not supported by this node yet",
        ),
        (
            r#"{"terms":{"field":"ip","include":["1.2.3.4"]}}"#,
            "[include] of the ip field [ip] is not supported by this node yet",
        ),
        (r#"{"terms":{"field":"ip"}}"#, "keyword"),
        (r#"{"value_count":{"field":"ip"}}"#, "numeric Raw"),
        (
            r#"{"sum":{"field":"ip"}}"#,
            "Field [ip] of type [ip] is not supported for aggregation [sum]",
        ),
        (r#"{"terms":{"field":"b"}}"#, "numeric Boolean"),
        (
            r#"{"percentiles":{"field":"b"}}"#,
            "aggregating a [boolean] field [b] is not supported by this node yet",
        ),
        (
            r#"{"sum":{"field":"w"}}"#,
            "Field [w] of type [wildcard] is not supported for aggregation [sum]",
        ),
        (
            r#"{"sum":{"field":"sf"}}"#,
            "aggregating a [scaled_float] field [sf] is not supported by this node yet",
        ),
        (
            r#"{"sum":{"field":"k"}}"#,
            "Field [k] of type [keyword] is not supported for aggregation [sum]",
        ),
    ] {
        assert_eq!(outcome(agg), want, "{agg}");
    }
}
