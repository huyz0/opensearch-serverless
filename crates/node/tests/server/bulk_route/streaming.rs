//! The stock refusal over an actual HTTP/1.1 listener.

use oss_blob::{BlobStore, S3Op};
use oss_node::security_authz::{Rule, rule_of};
use oss_rest::Method;
use serde_json::{Value, json};

use super::{rig, support};

const REFUSAL: &str = "Validation Failed: 1: Unable to initiate request / response streaming over non-streaming channel;";

#[test]
fn streaming_bulk_checks_all_four_methods_and_paths_without_applying_writes() {
    let r = rig(8 << 10);
    let counts = || S3Op::ALL.map(|op| r.store.meter().count(op));
    let before = counts();
    for (method, action) in [("POST", Method::Post), ("PUT", Method::Put)] {
        for (pattern, path) in [
            ("/_bulk/stream", "/_bulk/stream"),
            ("/{index}/_bulk/stream", "/docs/_bulk/stream"),
        ] {
            assert_eq!(rule_of(false, Some(action), pattern), Rule::Bulk);
            let body = b"{\"index\":{\"_index\":\"docs\",\"_id\":\"test\"}}\n{\"n\":1}\n";
            let result = support::request(r.server.local_addr(), method, path, Some(body));
            assert_eq!(result.status, 400, "{}", result.text());
            let actual: Value = serde_json::from_slice(&result.body).unwrap();
            assert_eq!(
                actual,
                json!({
                    "error":{
                        "root_cause":[{"type":"action_request_validation_exception","reason":REFUSAL}],
                        "type":"action_request_validation_exception",
                        "reason":REFUSAL,
                    },
                    "status":400,
                })
            );
        }
    }
    assert_eq!(counts(), before);
}

#[test]
fn streaming_bulk_validates_options_before_refusing_the_transport() {
    let r = rig(8 << 10);
    let before = S3Op::ALL.map(|op| r.store.meter().count(op));
    for (query, reason, cause) in [
        (
            "?batch_size=abc",
            "Failed to parse int parameter [batch_size] with value [abc]",
            Some("abc"),
        ),
        (
            "?batch_interval=oops",
            "failed to parse [oops]",
            Some("oop"),
        ),
        ("?timeout=oops", "failed to parse [oops]", Some("oop")),
        (
            "?batch_interval=0ms",
            "The batch_interval value should be non-negative [0ms].",
            None,
        ),
        (
            "?batch_size=0",
            "The batch_size value should be non-negative [0].",
            None,
        ),
        (
            "?require_alias=bad",
            "Failed to parse value [bad] as only [true] or [false] are allowed.",
            None,
        ),
        ("?batch_interval=1nanos&refresh=unrecognized", REFUSAL, None),
        (
            "?_source=false",
            "request [/_bulk/stream] contains unrecognized parameter: [_source]",
            None,
        ),
    ] {
        let path = format!("/_bulk/stream{query}");
        let response = support::request(r.server.local_addr(), "POST", &path, None);
        assert_eq!(response.status, 400, "{query} {}", response.text());
        let value: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(value["error"]["reason"], reason, "{query}");
        if let Some(token) = cause {
            assert_eq!(
                value["error"]["caused_by"],
                json!({"type":"number_format_exception","reason":format!("For input string: \"{token}\"")})
            );
        }
    }
    assert_eq!(S3Op::ALL.map(|op| r.store.meter().count(op)), before);
}
