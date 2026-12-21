//! docs/specs/field-caps-api: `_field_caps` end to end.

use crate::support::{Node, counts, request, start};
#[cfg(feature = "coordinator")]
use crate::support::{put_shard_copy, put_variant};

fn caps(node: &Node, path: &str) -> (u16, String) {
    let r = request(node.addr(), "GET", path, None);
    (r.status, r.text())
}

const TITLE: &str = r#""title":{"text":{"type":"text","searchable":true,"aggregatable":false}}"#;
const TAG: &str = r#""tag":{"keyword":{"type":"keyword","searchable":true,"aggregatable":true}}"#;
const YEAR: &str = r#""year":{"integer":{"type":"integer","searchable":true,"aggregatable":true}}"#;
const PUBLISHED: &str =
    r#""published":{"date":{"type":"date","searchable":true,"aggregatable":true}}"#;

fn variant(node: &Node, name: &str, from: &str, to: &str) {
    crate::support::put_variant(&node.store, "compat-term", name, |j| j.replace(from, to));
}

// AC-1
#[test]
fn every_mapped_field_is_listed_with_its_capabilities() {
    let node = start();
    let (status, body) = caps(&node, "/compat-term/_field_caps?fields=*");
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        format!(r#"{{"indices":["compat-term"],"fields":{{{PUBLISHED},{TAG},{TITLE},{YEAR}}}}}"#)
    );
}

// AC-2
#[test]
fn fields_takes_names_and_patterns_and_leaves_out_what_matches_nothing() {
    let node = start();
    let (_, body) = caps(&node, "/compat-term/_field_caps?fields=ta*,year,nope");
    assert_eq!(
        body,
        format!(r#"{{"indices":["compat-term"],"fields":{{{TAG},{YEAR}}}}}"#)
    );
    let (_, body) = caps(&node, "/compat-term/_field_caps?fields=*ear,t*e,p*b*d,y*x");
    assert_eq!(
        body,
        format!(r#"{{"indices":["compat-term"],"fields":{{{PUBLISHED},{TITLE},{YEAR}}}}}"#)
    );
    let (status, body) = caps(&node, "/compat-term/_field_caps?fields=zzz");
    assert_eq!(status, 200, "{body}");
    assert_eq!(body, r#"{"indices":["compat-term"],"fields":{}}"#);
}

// AC-3
#[test]
fn index_doc_values_and_fielddata_decide_searchable_and_aggregatable() {
    let node = start();
    variant(
        &node,
        "caps",
        r#"\"year\":{\"type\":\"integer\"}"#,
        r#"\"year\":{\"type\":\"integer\",\"index\":false,\"doc_values\":false}"#,
    );
    let (_, body) = caps(&node, "/caps/_field_caps?fields=year");
    assert!(
        body.contains(r#""searchable":false,"aggregatable":false"#),
        "{body}"
    );
    variant(
        &node,
        "caps2",
        r#"\"title\":{\"type\":\"text\"}"#,
        r#"\"title\":{\"type\":\"text\",\"fielddata\":true}"#,
    );
    let (_, body) = caps(&node, "/caps2/_field_caps?fields=title");
    assert!(
        body.contains(r#""searchable":true,"aggregatable":true"#),
        "{body}"
    );
}

// AC-4
#[test]
fn several_indices_merge_by_type_and_name_the_indices_that_differ() {
    let node = start();
    variant(
        &node,
        "other",
        r#"\"year\":{\"type\":\"integer\"}"#,
        r#"\"year\":{\"type\":\"long\"},\"extra\":{\"type\":\"keyword\"}"#,
    );
    variant(
        &node,
        "dark",
        r#"\"tag\":{\"type\":\"keyword\"}"#,
        r#"\"tag\":{\"type\":\"keyword\",\"index\":false}"#,
    );
    let (status, body) = caps(
        &node,
        "/compat-term,other/_field_caps?fields=year,title,extra",
    );
    assert_eq!(status, 200, "{body}");
    assert!(
        body.starts_with(r#"{"indices":["compat-term","other"],"fields":{"#),
        "{body}"
    );
    assert!(
        body.contains(r#""integer":{"type":"integer","searchable":true,"aggregatable":true,"indices":["compat-term"]}"#),
        "{body}"
    );
    assert!(
        body.contains(
            r#""long":{"type":"long","searchable":true,"aggregatable":true,"indices":["other"]}"#
        ),
        "{body}"
    );
    assert!(body.contains(TITLE), "{body}");
    assert!(
        body.contains(
            r#""extra":{"keyword":{"type":"keyword","searchable":true,"aggregatable":true}}"#
        ),
        "{body}"
    );
    let (_, body) = caps(&node, "/compat-term,dark/_field_caps?fields=tag");
    assert!(
        body.contains(
            r#""searchable":false,"aggregatable":true,"non_searchable_indices":["dark"]"#
        ),
        "{body}"
    );
}

// AC-5
#[test]
fn a_call_without_fields_and_an_unknown_parameter_are_refused() {
    let node = start();
    let (status, body) = caps(&node, "/compat-term/_field_caps");
    assert_eq!(status, 400, "{body}");
    assert!(body.contains("illegal_argument_exception"), "{body}");
    assert!(
        body.contains("specified fields can't be null or empty"),
        "{body}"
    );
    let (status, body) = caps(&node, "/compat-term/_field_caps?fields=*&q=a");
    assert_eq!(status, 400, "{body}");
}

#[test]
fn field_caps_rejects_bad_selectors_and_options_before_lookup() {
    let node = start();
    let before = counts(&node.store);
    for (query, reason) in [
        ("", "specified fields can't be null or empty"),
        ("fields=", "specified fields can't be null or empty"),
        ("fields=,,", "specified fields can't be null or empty"),
        (
            "fields=tag&expand_wildcards=open,OPEN",
            "No valid expand wildcard value [OPEN]",
        ),
        (
            "fields=tag&allow_no_indices=0",
            "Could not convert [allow_no_indices] to boolean",
        ),
        (
            "fields=tag&ignore_unavailable=1",
            "Could not convert [ignore_unavailable] to boolean",
        ),
        (
            "fields=tag&include_unmapped=maybe",
            "only [true] or [false]",
        ),
    ] {
        let (status, text) = caps(&node, &format!("/missing/_field_caps?{query}"));
        assert_eq!(status, 400, "{query}: {text}");
        assert!(text.contains(reason), "{query}: {text}");
        assert_eq!(counts(&node.store), before);
    }
}

#[test]
fn field_caps_honors_blank_flags_and_unique_selectors() {
    let node = start();
    let path = "/compat-term/_field_caps?fields=tag";
    let one = caps(&node, path);
    assert_eq!(one.0, 200);
    for suffix in [
        ",tag,,tag",
        "&expand_wildcards=all,none,closed,hidden,open",
        "&include_unmapped=%20&allow_no_indices=%20&ignore_unavailable=%20",
    ] {
        assert_eq!(caps(&node, &format!("{path}{suffix}")), one);
    }
    assert_eq!(
        caps(&node, "/absent/_field_caps?fields=tag&ignore_unavailable").0,
        404
    );
}

#[test]
fn field_caps_checks_decoded_content_for_empty_chunked_requests() {
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::time::Duration;
    let node = start();
    for (chunks, status) in [("0\r\n\r\n", "200"), ("1\r\n \r\n0\r\n\r\n", "400")] {
        let mut stream = TcpStream::connect(node.addr()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        write!(stream,"POST /compat-term/_field_caps?fields=tag HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Type: application/json\r\nTransfer-Encoding: chunked\r\n\r\n{chunks}").unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        assert_eq!(
            response.split_whitespace().nth(1),
            Some(status),
            "{response}"
        );
    }
}

#[test]
fn field_caps_constant_filters_preserve_index_errors_and_warm_cost() {
    let node = start();
    let path = "/compat-term/_field_caps?fields=tag";
    let plain = caps(&node, path);
    assert_eq!(plain.0, 200);
    let warm = counts(&node.store);
    let none = r#"{"index_filter":{"match_none":{}}}"#;
    let cold = start();
    let filtered = request(cold.addr(), "POST", path, Some(none.as_bytes()));
    assert_eq!(filtered.status, 200, "{}", filtered.text());
    assert_eq!(counts(&cold.store), warm);
    for method in ["POST", "GET"] {
        for clause in ["must", "should", "filter", "must_not"] {
            for query in ["match_all", "match_none"] {
                let body = serde_json::json!({"index_filter":{"bool":{(clause):{(query):{}}}}})
                    .to_string();
                let r = request(node.addr(), method, path, Some(body.as_bytes()));
                let expected = if clause == "must_not" || query == "match_all" {
                    plain.1.as_str()
                } else {
                    r#"{"indices":[],"fields":{}}"#
                };
                assert_eq!(r.text(), expected, "{body}");
                assert_eq!(counts(&node.store), warm);
            }
        }
        for (query, expected) in [
            ("{}", plain.1.as_str()),
            (r#"{"index_filter":{"match_all":{}}}"#, plain.1.as_str()),
            (none, r#"{"indices":[],"fields":{}}"#),
        ] {
            let r = request(node.addr(), method, path, Some(query.as_bytes()));
            assert_eq!(r.status, 200, "{method} {query}: {}", r.text());
            assert_eq!(r.text(), expected, "{method} {query}");
            assert_eq!(counts(&node.store), warm);
        }
    }
    let missing = request(
        node.addr(),
        "POST",
        "/absent/_field_caps?fields=tag",
        Some(none.as_bytes()),
    );
    assert_eq!(missing.status, 404, "{}", missing.text());
}

#[test]
fn field_caps_refuses_unsupported_filters_before_storage() {
    let node = start();
    let before = counts(&node.store);
    for body in [
        r#"{"query":{"match_all":{}}}"#,
        r#"{"index_filter":{"term":{"x":1}}}"#,
        r#"{"index_filter":{"match_all":{"unexpected":true}}}"#,
        r#"{"index_filter":{"match_none":{},"match_all":{}}}"#,
        r#"{"index_filter":{"bool":{"must":{"match_all":{}},"filter":{"match_none":{}}}}}"#,
        r#"{"index_filter":{"bool":{"must":{"match_all":{}}},"match_none":{}}}"#,
        r#"{"index_filter":{"bool":{"must":{"match_all":{}}}},"ignored":true}"#,
        r#"{"index_filter":null}"#,
        r#"{"index_filter":{}}"#,
        r#"{"index_filter":{"match_none":{}},"ignored":true}"#,
        r#"{"index_filter":{"match_none":{}}} {}"#,
        "[]",
        "{}{}",
        "{",
    ] {
        let r = request(
            node.addr(),
            "POST",
            "/missing/_field_caps?fields=tag",
            Some(body.as_bytes()),
        );
        assert_eq!(r.status, 400, "{body}: {}", r.text());
        if body.starts_with(r#"{"query":"#) {
            assert!(
                r.text().contains("request does not support [query]"),
                "{}",
                r.text()
            );
        }
        assert_eq!(counts(&node.store), before);
    }
}

// AC-6
#[test]
fn an_unknown_index_is_not_found_and_a_pattern_is_refused() {
    let node = start();
    let (status, body) = caps(&node, "/no-such-index/_field_caps?fields=*");
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("index_not_found_exception"), "{body}");
    for path in [
        "/comp*/_field_caps?fields=*",
        "/_all/_field_caps?fields=*",
        "/_field_caps?fields=*",
    ] {
        let (status, body) = caps(&node, path);
        assert_eq!(status, 400, "{path}: {body}");
        assert!(
            body.contains("illegal_argument_exception"),
            "{path}: {body}"
        );
        assert!(
            body.contains("not supported by this node yet"),
            "{path}: {body}"
        );
    }
}

// AC-7
#[cfg(feature = "coordinator")]
#[test]
fn an_index_of_two_shards_answers_as_one_of_one() {
    let node = start();
    put_variant(&node.store, "compat-term", "two", |j| {
        j.replace(r#""number_of_shards":1"#, r#""number_of_shards":2"#)
    });
    put_shard_copy(&node.store, "compat-term", "compat-term-uuid", 1);
    let (status, two) = caps(&node, "/two/_field_caps?fields=*");
    assert_eq!(status, 200, "{two}");
    let (_, one) = caps(&node, "/compat-term/_field_caps?fields=*");
    assert_eq!(two, one.replace(r#"["compat-term"]"#, r#"["two"]"#));
}

// AC-8
#[test]
fn get_and_post_answer_alike_and_a_warm_call_makes_no_request() {
    let node = start();
    let (status, got) = caps(&node, "/compat-term/_field_caps?fields=*");
    assert_eq!(status, 200, "{got}");
    let warm = counts(&node.store);
    let post = request(
        node.addr(),
        "POST",
        "/compat-term/_field_caps?fields=*",
        None,
    );
    assert_eq!((post.status, post.text()), (200, got));
    assert_eq!(counts(&node.store), warm);
}

// AC-9
#[test]
fn include_unmapped_names_the_indices_lacking_a_field() {
    let node = start();
    variant(
        &node,
        "other",
        r#"\"year\":{\"type\":\"integer\"}"#,
        r#"\"year\":{\"type\":\"integer\"},\"extra\":{\"type\":\"keyword\"}"#,
    );
    // Named out of order: the answer lists them by name.
    let path = "/other,compat-term/_field_caps?fields=year,extra&include_unmapped=true";
    let (status, body) = caps(&node, path);
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body,
        concat!(
            r#"{"indices":["compat-term","other"],"fields":{"extra":{"#,
            r#""keyword":{"type":"keyword","searchable":true,"aggregatable":true,"indices":["other"]},"#,
            r#""unmapped":{"type":"unmapped","searchable":false,"aggregatable":false,"indices":["compat-term"]}},"#,
            r#""year":{"integer":{"type":"integer","searchable":true,"aggregatable":true}}}}"#,
        )
    );
    // An empty value is true; `false` is the answer without it.
    assert_eq!(caps(&node, &path.replace("=true", "=")).1, body);
    let (status, plain) = caps(&node, &path.replace("=true", "=false"));
    assert_eq!(status, 200, "{plain}");
    assert!(!plain.contains("unmapped"), "{plain}");
    // A bad value is refused before any index is opened.
    let (status, refused) = caps(
        &node,
        "/missing/_field_caps?fields=year&include_unmapped=maybe",
    );
    assert_eq!(status, 400, "{refused}");
    assert!(
        refused.contains(r#""type":"illegal_argument_exception","reason":"Failed to parse value [maybe] as only [true] or [false] are allowed.""#),
        "{refused}"
    );
}
