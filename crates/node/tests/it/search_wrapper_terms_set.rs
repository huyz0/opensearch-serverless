//! docs/specs/query-wrapper-terms-set: `wrapper` and `terms_set` through HTTP.

use crate::support::{request, start};

fn post(body: &str) -> (u16, String) {
    let node = start();
    let r = request(
        node.addr(),
        "POST",
        "/compat-paging-sort/_search",
        Some(body.as_bytes()),
    );
    (r.status, r.text())
}

#[test]
fn a_wrapper_answers_as_the_query_it_holds() {
    // base64 of {"term":{"tag":"manual"}}
    let (status, wrapped) =
        post(r#"{"query":{"wrapper":{"query":"eyJ0ZXJtIjp7InRhZyI6Im1hbnVhbCJ9fQ=="}}}"#);
    assert_eq!(status, 200, "{wrapped}");
    let (status, direct) = post(r#"{"query":{"term":{"tag":"manual"}}}"#);
    assert_eq!(status, 200, "{direct}");
    let hits = |t: &str| t.split_once(r#""hits":"#).map(|(_, h)| h.to_owned());
    assert_eq!(hits(&wrapped), hits(&direct));
    assert!(direct.contains(r#""_id":"3""#), "{direct}");
}

#[test]
fn terms_set_matches_by_each_document_minimum() {
    // Every document's `year` is far above the one tag a keyword holds.
    let (status, text) = post(
        r#"{"query":{"terms_set":{"tag":{"terms":["manual","guide"],"minimum_should_match_field":"year"}}},"size":0}"#,
    );
    assert_eq!(status, 200, "{text}");
    assert!(
        text.contains(r#""total":{"value":0,"relation":"eq"}"#),
        "{text}"
    );
    let (status, text) = post(r#"{"query":{"terms_set":{"tag":{"terms":["manual"]}}}}"#);
    assert_eq!(status, 400, "{text}");
    assert!(
        text.contains("No minimum should match has been specified"),
        "{text}"
    );
}
