//! Mapping changes that can affect takeover's native ANN write admission.

use std::sync::Arc;

use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{Emulator, S3Op};

use super::{Traffic, boot, call};
use crate::support;

#[test]
fn native_mapping_update_cannot_expand_an_unpublished_wal_record() {
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 19)),
        "ann",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let node = boot(&server);
    call(
        &node,
        "PUT",
        "/native",
        Some(
            r#"{"settings":{"index.knn":true,"number_of_replicas":0,"refresh_interval":"-1"},"mappings":{"dynamic":"false_allow_templates","dynamic_templates":[{"numbers":{"match":"unmapped","match_mapping_type":"long","mapping":{"type":"long"}}}],"properties":{"v":{"type":"knn_vector","dimension":2,"method":{"engine":"extended","name":"ivf"}}}}}"#,
        ),
    );
    // Long points and doc values for these ignored numbers would exceed
    // the native writer's portable block limit after a mapping change.
    let document = format!(r#"{{"v":[1,0],"unmapped":[{}0]}}"#, "0,".repeat(139_999));
    let indexed = support::request(
        node.addr(),
        "PUT",
        "/native/_doc/1",
        Some(document.as_bytes()),
    );
    assert_eq!(indexed.status, 201, "{}", indexed.text());
    let before = Traffic::sample(&server);
    let changed = support::request(
        node.addr(),
        "PUT",
        "/native/_mapping",
        Some(br#"{"properties":{"unmapped":{"type":"long"}}}"#),
    );
    assert_eq!(changed.status, 400, "{}", changed.text());
    assert!(changed.text().contains("fixed for WAL replay"));
    let automatic = support::request(
        node.addr(),
        "PUT",
        "/native/_doc/2",
        Some(br#"{"v":[0,1],"unmapped":0}"#),
    );
    assert_eq!(automatic.status, 400, "{}", automatic.text());
    assert!(automatic.text().contains("fixed for WAL replay"));
    let change = before.since(&server);
    assert_eq!(change.count(S3Op::Put), 0);
    assert_eq!(change.written, 0);
    let stored = call(&node, "GET", "/native/_mapping", None);
    assert!(stored["native"]["mappings"]["properties"]["unmapped"].is_null());
}
