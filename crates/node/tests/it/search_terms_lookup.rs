//! docs/specs/query-terms-lookup: a node that reads no documents refuses a
//! `terms` lookup.

use crate::support::{request, start};

#[test]
fn a_reader_without_document_reads_refuses_a_terms_lookup() {
    let node = start();
    let body = r#"{"query":{"terms":{"tag":{"index":"users","id":"2","path":"tags"}}}}"#;
    let r = request(
        node.addr(),
        "POST",
        "/compat-paging-sort/_search",
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text()
            .contains("the [terms] lookup here is not supported by this node yet"),
        "{}",
        r.text()
    );
}
