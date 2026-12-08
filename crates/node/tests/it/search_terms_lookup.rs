//! docs/specs/query-terms-lookup: a node that reads no documents refuses a
//! `terms` lookup; docs/specs/query-percolate-indexed: with the security
//! plugin on, an indexed `percolate` document is refused and never read.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_node::search::DocSource;
use oss_node::search::scope::{ReadScope, ReadView};
use oss_rest::{Request, RestError};

use crate::support::{counts, request, start};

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

/// Counts every read; holds one document at version 1.
struct Counted(Arc<AtomicUsize>);

impl DocSource for Counted {
    fn source(&self, _: &str, _: &str, _: Option<&str>) -> Result<Option<Vec<u8>>, RestError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Some(br#"{"tag":"a"}"#.to_vec()))
    }

    fn document(
        &self,
        _: &str,
        _: &str,
        _: Option<&str>,
    ) -> Result<Option<(Vec<u8>, i64)>, RestError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(Some((br#"{"tag":"a"}"#.to_vec(), 1)))
    }
}

/// The security plugin, letting every request through unnarrowed.
struct Open;

impl ReadScope for Open {
    fn scope(&self, _: &Request<'_>, _: &'static str) -> Result<Option<ReadView>, RestError> {
        Ok(None)
    }
}

#[test]
fn under_the_security_plugin_an_indexed_percolate_document_is_refused_unread() {
    let node = start();
    let reads = Arc::new(AtomicUsize::new(0));
    assert!(
        node.service
            .set_doc_source(Arc::new(Counted(Arc::clone(&reads))))
    );
    assert!(node.service.set_read_scope(Arc::new(Open)));
    let body = r#"{"query":{"percolate":{"field":"query","index":"docs","id":"1"}}}"#;
    let r = request(
        node.addr(),
        "POST",
        "/compat-paging-sort/_search",
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text().contains("percolating an indexed document here"),
        "{}",
        r.text()
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0, "nothing is read");
}

#[test]
fn a_count_rejects_a_url_query_before_a_body_lookup_runs() {
    let node = start();
    let reads = Arc::new(AtomicUsize::new(0));
    assert!(
        node.service
            .set_doc_source(Arc::new(Counted(Arc::clone(&reads))))
    );
    let before = counts(&node.store);
    let body = r#"{"query":{"terms":{"tag":{"index":"users","id":"2","path":"tag"}}}}"#;
    let r = request(
        node.addr(),
        "POST",
        "/compat-paging-sort/_count?q=x&ignore_unavailable=true",
        Some(body.as_bytes()),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text().contains("unrecognized parameter: [q]"),
        "{}",
        r.text()
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0, "no lookup");
    assert_eq!(counts(&node.store), before, "no target open");
}
