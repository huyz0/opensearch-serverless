//! docs/specs/search-url-params, docs/specs/msearch-tuning-params and
//! docs/specs/dashboards-request-params: the URL parameters and header
//! values of `_msearch`.

use crate::support::{request, start};

fn msearch(query: &str, header: &str) -> (u16, String) {
    let node = start();
    let body = format!("{header}\n{{}}\n");
    let r = request(
        node.addr(),
        "POST",
        &format!("/compat-paging-sort/_msearch{query}"),
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

#[test]
fn msearch_header_keys_that_tune_a_search_are_accepted_without_effect() {
    for header in [
        r#"{"search_type":"query_then_fetch"}"#,
        r#"{"request_cache":true}"#,
        r#"{"ccs_minimize_roundtrips":"true"}"#,
        r#"{"allow_no_indices":true}"#,
        r#"{"expand_wildcards":"open"}"#,
        r#"{"max_concurrent_shard_requests":5}"#,
        r#"{"pre_filter_shard_size":1}"#,
    ] {
        let (status, text) = msearch("", header);
        assert_eq!(status, 200, "{header}: {text}");
        assert!(text.contains(r#""status":200"#), "{header}: {text}");
        assert!(text.contains(r#""total":{"value":5"#), "{header}: {text}");
    }
    let (_, text) = msearch("", r#"{"search_type":"dfs_query_then_fetch"}"#);
    assert!(text.contains("not supported by this node yet"), "{text}");
    let (_, text) = msearch("", r#"{"search_type":"nonsense"}"#);
    assert!(text.contains("No search type for [nonsense]"), "{text}");
    let (_, text) = msearch("", r#"{"expand_wildcards":"closed"}"#);
    assert!(text.contains("not supported by this node yet"), "{text}");
}

#[test]
fn msearch_header_values_are_read_as_text_as_stock_reads_them() {
    // Dashboards sends its session's `preference` as a number.
    for header in [
        r#"{"preference":1764750000000}"#,
        r#"{"preference":true,"routing":7}"#,
        r#"{"index":["compat-paging-sort"]}"#,
        r#"{"index":"compat-paging-sort","preference":"abc"}"#,
    ] {
        let (status, text) = msearch("", header);
        assert_eq!(status, 200, "{header}: {text}");
        assert!(text.contains(r#""status":200"#), "{header}: {text}");
    }
    let (_, text) = msearch("", r#"{"preference":{"a":1}}"#);
    assert!(text.contains("not supported by this node yet"), "{text}");
    let (_, text) = msearch("", r#"{"index":[["x"]]}"#);
    assert!(text.contains("not supported by this node yet"), "{text}");
}

#[test]
fn msearch_url_parameters_that_tune_are_accepted_and_the_total_can_be_a_number() {
    for query in [
        "?max_concurrent_searches=2",
        "?max_concurrent_shard_requests=5",
        "?pre_filter_shard_size=1",
        "?search_type=query_then_fetch",
        "?ccs_minimize_roundtrips=true",
        "?ignore_throttled=true",
        "?allow_no_indices=false",
        "?expand_wildcards=open",
    ] {
        let (status, text) = msearch(query, "{}");
        assert_eq!(status, 200, "{query}: {text}");
        assert!(text.contains(r#""status":200"#), "{query}: {text}");
        assert!(text.contains(r#""total":{"value":5"#), "{query}: {text}");
    }
    let (status, text) = msearch("?rest_total_hits_as_int=true", "{}");
    assert_eq!(status, 200, "{text}");
    assert!(text.contains(r#""hits":{"total":5,"#), "{text}");
    let (status, text) = msearch("?search_type=dfs_query_then_fetch", "{}");
    assert_eq!(status, 400, "{text}");
    assert_eq!(msearch("?no_such_parameter=true", "{}").0, 400);
}

#[test]
fn msearch_typed_keys_types_the_aggregations_of_every_item() {
    let node = start();
    let aggs =
        r#"{"size":0,"aggs":{"lo":{"min":{"field":"year"}},"by":{"terms":{"field":"year"}}}}"#;
    let body = format!("{{}}\n{aggs}\n{{}}\n{aggs}\n");
    let run = |query: &str| {
        let r = request(
            node.addr(),
            "POST",
            &format!("/compat-paging-sort/_msearch{query}"),
            Some(body.as_bytes()),
        );
        (r.status, r.text())
    };
    let (status, typed) = run("?typed_keys=true");
    assert_eq!(status, 200, "{typed}");
    assert_eq!(typed.matches(r#""min#lo":{"#).count(), 2, "{typed}");
    assert_eq!(typed.matches("#by\":{").count(), 2, "{typed}");
    let (_, plain) = run("");
    assert!(!plain.contains('#'), "{plain}");
    let (_, off) = run("?typed_keys=false");
    assert!(!off.contains('#'), "{off}");
    assert_eq!(run("?typed_keys=maybe").0, 400);
}
