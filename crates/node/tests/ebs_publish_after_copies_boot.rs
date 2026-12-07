//! docs/specs/ebs-copy-confirm AC-35: a booted writer with
//! `OSS_EBS_PUBLISH_AFTER_COPIES` publishes a refresh only when the rule's
//! copies are kept (`enforce`), or whatever the holders answer (`observe`).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]

#[path = "support/mod.rs"]
mod support;

use oss_node::boot::{NodeConfig, start};
use oss_testkit::TempDir;

/// What a lone node whose gate is `mode` with `copies` copies in one zone
/// does with one document: the write's status and body, and whether a
/// refresh then published it. Visibility `owner`: the refresh publishes,
/// rather than answer once the tail serves the write.
fn one_document(mode: &str, copies: &str) -> (u16, String, bool) {
    let dir = TempDir::new("publish-after-copies");
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_EBS_PUBLISH_AFTER_COPIES" => Some(mode.to_owned()),
        "OSS_EBS_MIN_COPIES" => Some(copies.to_owned()),
        "OSS_EBS_MIN_ZONES" => Some("1".to_owned()),
        "OSS_EBS_COPY_DEADLINE_MILLIS" => Some("500".to_owned()),
        "OSS_REFRESH_VISIBILITY" => Some("owner".to_owned()),
        _ => None,
    };
    let node = start(&NodeConfig::from_lookup(lookup).expect("valid")).expect("starts");
    let addr = node.addr();
    assert_eq!(support::request(addr, "PUT", "/logs", None).status, 200);
    let put = support::request(addr, "PUT", "/logs/_doc/1", Some(br#"{"n":1}"#));
    let refresh = support::request(addr, "POST", "/logs/_refresh", None);
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    let published = refresh.status == 200 && refresh.text() == ok;
    (put.status, put.text(), published)
}

fn written_and_published(mode: &str, copies: &str) -> bool {
    let (status, body, published) = one_document(mode, copies);
    assert!(status == 200 || status == 201, "{mode} {copies}: {body}");
    published
}

// docs/specs/ebs-copy-confirm AC-35
#[test]
fn a_lone_writer_publishes_only_when_the_rule_needs_no_other_copy_or_it_observes() {
    assert!(written_and_published("off", "2"), "no gate");
    assert!(
        written_and_published("enforce", "1"),
        "the writer alone is enough"
    );
    assert!(
        written_and_published("observe", "2"),
        "observe publishes anyway"
    );
    let (status, body, published) = one_document("enforce", "2");
    assert!(
        !(200..300).contains(&status),
        "no holder: the shard is not taken"
    );
    assert!(body.contains("too few holders"), "{body}");
    assert!(!published, "nothing to publish");
}

/// `pairs` in the cluster register under `root`, as a `PUT` sets them.
fn seed(root: &std::path::Path, pairs: &[(&str, Option<&str>)]) {
    let store: std::sync::Arc<dyn oss_blob::BlobStore> =
        std::sync::Arc::new(oss_blob::FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(pairs, &mut buf)
        .unwrap();
}

// docs/specs/ebs-settings AC-3
#[test]
fn a_running_writer_follows_the_copy_settings_of_the_cluster_register() {
    let dir = TempDir::new("publish-after-copies-follow");
    seed(
        dir.path(),
        &[
            ("serverless.copies.publish_gate", Some("enforce")),
            ("serverless.copies.min_zones", Some("1")),
            ("serverless.copies.confirm_timeout_millis", Some("500")),
        ],
    );
    let root = dir.path().display().to_string();
    let lookup = |key: &str| match key {
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_REFRESH_VISIBILITY" => Some("owner".to_owned()),
        "OSS_CLUSTER_SETTINGS_POLL_MS" => Some("100".to_owned()),
        _ => None,
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    let node = start(&config).expect("starts");
    let addr = node.addr();
    assert_eq!(support::request(addr, "PUT", "/logs", None).status, 200);
    // Two copies and no holder: the shard is not taken.
    let put = support::request(addr, "PUT", "/logs/_doc/1", Some(br#"{"n":1}"#));
    assert!(put.text().contains("too few holders"), "{}", put.text());
    // One copy, set in the register, is followed without a restart; the
    // mode stays enforce.
    let set_min = |n: &str| {
        let body = format!(r#"{{"persistent":{{"serverless.copies.min":"{n}"}}}}"#);
        let reply = support::request(addr, "PUT", "/_cluster/settings", Some(body.as_bytes()));
        assert_eq!(reply.status, 200, "{}", reply.text());
    };
    set_min("1");
    let until = |what: &dyn Fn() -> bool| {
        let end = std::time::Instant::now()
            .checked_add(std::time::Duration::from_secs(20))
            .expect("near");
        while !what() {
            assert!(std::time::Instant::now() < end, "never");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    until(&|| {
        let put = support::request(addr, "PUT", "/logs/_doc/1", Some(br#"{"n":1}"#));
        (200..300).contains(&put.status)
            && support::request(addr, "POST", "/logs/_refresh", None).text() == ok
    });
    // Two again: still enforcing, a new write is not published.
    set_min("2");
    std::thread::sleep(std::time::Duration::from_millis(500));
    let put = support::request(addr, "PUT", "/logs/_doc/2", Some(br#"{"n":2}"#));
    assert!((200..300).contains(&put.status), "{}", put.text());
    let refresh = support::request(addr, "POST", "/logs/_refresh", None);
    assert_ne!(
        refresh.text(),
        ok,
        "enforce kept: too few copies to publish"
    );
}
