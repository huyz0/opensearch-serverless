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
    // The host's own disk may be past stock's marks; placement by disk
    // class has tests of its own.
    let mut all = pairs.to_vec();
    all.push((
        "cluster.routing.allocation.disk.threshold_enabled",
        Some("false"),
    ));
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(&all, &mut buf)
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
        "OSS_LEASE_TTL_MS" => Some("3000".to_owned()),
        _ => None,
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    let node = start(&config).expect("starts");
    let addr = node.addr();
    assert_eq!(support::request(addr, "PUT", "/logs", None).status, 200);
    // docs/specs/ebs-settings AC-12: what the node's own lease says.
    let store = oss_blob::FsStore::new(dir.path()).expect("store");
    let key = oss_format::lease_key("", "n1").expect("key");
    let lease_short = || {
        use oss_blob::BlobStore;
        let mut buf = vec![0u8; oss_format::MAX_LEASE_BYTES];
        let read = store
            .read_register(&key, &mut buf)
            .expect("read")
            .expect("lease");
        oss_format::NodeLease::parse(&buf[..read.len])
            .expect("parses")
            .copies_short
    };
    assert_eq!(lease_short(), None, "nothing short yet");
    // Two copies and no holder: the shard is not taken.
    let put = support::request(addr, "PUT", "/logs/_doc/1", Some(br#"{"n":1}"#));
    assert!(put.text().contains("too few holders"), "{}", put.text());
    // docs/specs/ebs-settings AC-11: node stats name the short shard.
    let stats =
        || support::request(addr, "GET", "/_nodes/_local/stats/serverless_copies", None).text();
    let short = stats();
    assert!(
        short.contains(r#""short_shards":1,"short_shards_capped":false,"short_names":["logs[0]"]"#),
        "{short}"
    );
    let until = |what: &dyn Fn() -> bool| {
        let end = std::time::Instant::now()
            .checked_add(std::time::Duration::from_secs(20))
            .expect("near");
        while !what() {
            assert!(std::time::Instant::now() < end, "never");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    let uuid = {
        let got = support::request(addr, "GET", "/logs/_settings", None).text();
        let at = got.find(r#""uuid":""#).expect("uuid") + 8;
        got[at..].split('"').next().expect("closed").to_owned()
    };
    // The next renewal names the short shard and its index.
    until(&|| {
        lease_short()
            == Some(oss_format::CopiesShort {
                shards: 1,
                uuids: vec![uuid.clone()],
            })
    });
    // docs/specs/ebs-settings AC-13: health reads the lease.
    let health = |path: &str| support::request(addr, "GET", path, None);
    until(&|| {
        health("/_cluster/health")
            .text()
            .contains(r#""status":"yellow""#)
    });
    let all = health("/_cluster/health").text();
    assert!(all.contains(r#""unassigned_shards":1,"#), "{all}");
    assert!(all.contains(r#""yellow_reachable":true"#), "{all}");
    let index = health("/_cluster/health/logs?level=indices").text();
    assert!(
        index.contains(r#""logs":{"status":"yellow""#)
            && index.contains(r#""unassigned_shards":1,"#),
        "{index}"
    );
    assert!(
        index.contains(r#""active_shards_percent_as_number":50.0"#),
        "{index}"
    );
    let waited = health("/_cluster/health?wait_for_status=green&timeout=300ms");
    assert_eq!(waited.status, 408, "{}", waited.text());
    assert_eq!(
        health("/_cluster/health?wait_for_status=yellow").status,
        200
    );
    assert!(
        health("/_cat/health?h=status,unassign")
            .text()
            .starts_with("yellow 1")
    );
    // One copy, set in the register, is followed without a restart; the
    // mode stays enforce.
    let set_min = |n: &str| {
        let body = format!(r#"{{"persistent":{{"serverless.copies.min":"{n}"}}}}"#);
        let reply = support::request(addr, "PUT", "/_cluster/settings", Some(body.as_bytes()));
        assert_eq!(reply.status, 200, "{}", reply.text());
    };
    set_min("1");
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    until(&|| {
        let put = support::request(addr, "PUT", "/logs/_doc/1", Some(br#"{"n":1}"#));
        (200..300).contains(&put.status)
            && support::request(addr, "POST", "/logs/_refresh", None).text() == ok
    });
    let none = stats();
    assert!(none.contains(r#""short_shards":0,"#), "{none}");
    until(&|| lease_short().is_none());
    until(&|| {
        health("/_cluster/health")
            .text()
            .contains(r#""status":"green""#)
    });
    let index = health("/_cluster/health/logs").text();
    assert!(index.contains(r#""status":"green""#), "{index}");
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

// docs/specs/ebs-settings AC-9
#[test]
fn an_index_sets_its_own_copies_under_the_cluster_cap() {
    let dir = TempDir::new("publish-after-copies-index");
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
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    let published = |index: &str| {
        let put = support::request(
            addr,
            "PUT",
            &format!("/{index}/_doc/1"),
            Some(br#"{"n":1}"#),
        );
        (200..300).contains(&put.status)
            && support::request(addr, "POST", &format!("/{index}/_refresh"), None).text() == ok
    };
    // One copy, the index's own: the lone writer is enough.
    let solo = br#"{"settings":{"index.serverless.copies.min":1}}"#;
    assert_eq!(
        support::request(addr, "PUT", "/solo", Some(solo)).status,
        200
    );
    assert!(published("solo"), "the index's own count");
    // An index that sets none takes the cluster's two.
    assert_eq!(support::request(addr, "PUT", "/pair", None).status, 200);
    assert!(!published("pair"), "the cluster's count");
    let until = |index: &str| {
        let end = std::time::Instant::now()
            .checked_add(std::time::Duration::from_secs(20))
            .expect("near");
        while !published(index) {
            assert!(std::time::Instant::now() < end, "{index} never published");
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    };
    // An update reaches the open writer: the next write publishes.
    let one = br#"{"index.serverless.copies.min":1}"#;
    let reply = support::request(addr, "PUT", "/pair/_settings", Some(one));
    assert_eq!(reply.status, 200, "{}", reply.text());
    until("pair");
    // A count past the setting's bounds is refused.
    let nine = br#"{"index.serverless.copies.min":9}"#;
    assert_eq!(
        support::request(addr, "PUT", "/solo/_settings", Some(nine)).status,
        400
    );
    // The cluster's cap cuts every count, with no restart.
    assert_eq!(support::request(addr, "PUT", "/trio", None).status, 200);
    assert!(!published("trio"), "the cluster's count");
    let cap = br#"{"persistent":{"serverless.copies.max":1}}"#;
    let reply = support::request(addr, "PUT", "/_cluster/settings", Some(cap));
    assert_eq!(reply.status, 200, "{}", reply.text());
    until("trio");
}
