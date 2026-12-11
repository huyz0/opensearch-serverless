//! docs/specs/ebs-accept AC-1: a booted node creates an `ebs` index only
//! while `serverless.storage.ebs.enabled` is on and every live lease says
//! its build serves `ebs`; the descriptor carries the `ebs` format; turning
//! the switch off refuses new ones and keeps the existing one. AC-6: the
//! writer keeps its own copy, and holders copy from it with no GET.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

const EBS: &str =
    r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;

fn node(store: &Arc<dyn BlobStore>, root: &Path) -> Node {
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(Arc::clone(store), "")
        .unwrap()
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                // An `ebs` index is written to the quorum log: a fleet
                // without it is refused before the switch is asked.
                ("serverless.wal.node_log.quorum.enabled", Some("true")),
                (
                    "serverless.wal.node_log.quorum.replica.enabled",
                    Some("true"),
                ),
            ],
            &mut buf,
        )
        .unwrap();
    let copies = root.join("copies").display().to_string();
    let root = root.display().to_string();
    let lookup = |key: &str| match key {
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_NODE_ID" => Some("n1".to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        // The members a create checks are set by the dead-log pass.
        "OSS_JANITOR_EVERY_MS" => Some("200".to_owned()),
        _ => None,
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

/// The status of creating `name` with `body`, retried until `want` or 30 s.
fn create_until(node: &Node, name: &str, body: &str, want: u16) -> (u16, String) {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(30))
        .expect("a near instant");
    loop {
        let made = support::request(
            node.addr(),
            "PUT",
            &format!("/{name}"),
            Some(body.as_bytes()),
        );
        if made.status == want || Instant::now() > deadline {
            return (made.status, made.text());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn switch(node: &Node, on: bool) {
    let body = format!(r#"{{"persistent":{{"serverless.storage.ebs.enabled":{on}}}}}"#);
    let set = support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
}

#[test]
fn an_ebs_index_is_created_only_while_the_switch_is_on() {
    let dir = TempDir::new("ebs-accept-boot");
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(dir.path()).unwrap());
    let node = node(&store, dir.path());
    let off = support::request(node.addr(), "PUT", "/early", Some(EBS.as_bytes()));
    assert_eq!(off.status, 501, "{}", off.text());
    assert!(
        off.text().contains("serverless.storage.ebs.enabled"),
        "{}",
        off.text()
    );

    switch(&node, true);
    let (status, text) = create_until(&node, "logs", EBS, 200);
    assert_eq!(status, 200, "{text}");
    let descriptors =
        oss_meta::DescriptorStore::new(Arc::clone(&store), "", oss_meta::DeleteMode::Tombstone)
            .unwrap();
    let mut buf = vec![0u8; 1 << 20];
    let record = descriptors.get("logs", &mut buf).unwrap().expect("created");
    assert_eq!(record.format, oss_format::EBS_FORMAT);
    let plain = support::request(node.addr(), "PUT", "/plain", Some(b"{}"));
    assert_eq!(plain.status, 200, "{}", plain.text());
    let mut buf = vec![0u8; 1 << 20];
    let record = descriptors
        .get("plain", &mut buf)
        .unwrap()
        .expect("created");
    assert_eq!(record.format, oss_format::PLAIN_FORMAT);

    switch(&node, false);
    let (status, text) = create_until(&node, "later", EBS, 501);
    assert_eq!(status, 501, "{text}");
    let kept = support::request(node.addr(), "GET", "/logs/_settings", None);
    assert_eq!(kept.status, 200, "{}", kept.text());
    assert!(kept.text().contains(r#""ebs""#), "{}", kept.text());
}

fn put_cluster(node: &Node, body: &str) -> support::Reply {
    support::request(
        node.addr(),
        "PUT",
        "/_cluster/settings",
        Some(body.as_bytes()),
    )
}

// docs/specs/ebs-accept AC-4
#[test]
fn the_switch_and_a_cut_shape_never_stand_together() {
    let dir = TempDir::new("ebs-accept-shape");
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(dir.path()).unwrap());
    let node = node(&store, dir.path());
    switch(&node, true);
    for key in ["serverless.copies.max", "serverless.copies.min_zones"] {
        let cut = put_cluster(&node, &format!(r#"{{"persistent":{{"{key}":1}}}}"#));
        assert_eq!(cut.status, 400, "{key}: {}", cut.text());
        assert!(cut.text().contains("ebs index keeps"), "{}", cut.text());
    }
    let kept = put_cluster(&node, r#"{"persistent":{"serverless.copies.max":2}}"#);
    assert_eq!(kept.status, 200, "two is enough: {}", kept.text());
    // Forced zones stand in for the count, as the gates read them.
    let one = put_cluster(
        &node,
        r#"{"persistent":{"cluster.routing.allocation.awareness.attributes":"zone","cluster.routing.allocation.awareness.force.zone.values":"a"}}"#,
    );
    assert_eq!(one.status, 400, "one forced zone: {}", one.text());
    let three = put_cluster(
        &node,
        r#"{"persistent":{"cluster.routing.allocation.awareness.attributes":"zone","cluster.routing.allocation.awareness.force.zone.values":"a,b,c","serverless.copies.min_zones":1}}"#,
    );
    assert_eq!(three.status, 200, "three forced zones: {}", three.text());
    let back = put_cluster(
        &node,
        r#"{"persistent":{"cluster.routing.allocation.awareness.force.zone.values":null,"serverless.copies.min_zones":null}}"#,
    );
    assert_eq!(back.status, 200, "{}", back.text());

    switch(&node, false);
    let cut = put_cluster(&node, r#"{"persistent":{"serverless.copies.max":1}}"#);
    assert_eq!(cut.status, 200, "off, a cut is taken: {}", cut.text());
    let on = put_cluster(
        &node,
        r#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#,
    );
    assert_eq!(on.status, 400, "nor on over a cut: {}", on.text());
    let both = put_cluster(
        &node,
        r#"{"persistent":{"serverless.storage.ebs.enabled":true,"serverless.copies.max":null}}"#,
    );
    assert_eq!(both.status, 200, "{}", both.text());
}

/// Plants a live member `old` beside `n1`, its build serving no `ebs`
/// index and taking no role, so that nothing is placed on it.
fn plant_old_member(store: &Arc<dyn BlobStore>) {
    let mut buf = vec![0u8; oss_format::MAX_LEASE_BYTES];
    let key = oss_format::lease_key("", "n1").expect("key");
    let read = store
        .read_register(&key, &mut buf)
        .expect("read")
        .expect("n1's lease");
    let mut old = oss_format::NodeLease::parse(&buf[..read.len]).expect("parses");
    old.node_id = "old".to_owned();
    old.ephemeral_id = "e-old".to_owned();
    old.version = Some("java".to_owned());
    old.caps = oss_format::Caps::default();
    old.set_roles(Vec::<String>::new());
    // Enrolled as a member, as a node of that build would be.
    let members = oss_cluster::Membership::new(
        Arc::clone(store),
        "",
        Arc::new(oss_cluster::SystemClock),
        oss_cluster::LeaseConfig {
            ttl_millis: 600_000,
            max_members: 16,
            conditional_deletes: false,
        },
    )
    .expect("membership");
    members.renew(&old).expect("planted");
}

/// Whether a bulk of one document into `index` was taken, and its answer.
fn bulk(node: &Node, index: &str) -> (bool, String) {
    let body = format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"1\"}}}}\n{{\"n\":1}}\n");
    let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    let text = reply.text();
    (
        reply.status == 200 && text.contains("\"errors\":false"),
        text,
    )
}

/// Node `id` in `zone` of a fleet in three zones whose holders confirm
/// copies, its store at `root/store`.
fn zoned(store: &Arc<dyn BlobStore>, root: &Path, id: &str, zone: &str) -> Node {
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(Arc::clone(store), "")
        .unwrap()
        .update(
            &[
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                (
                    "cluster.routing.allocation.awareness.attributes",
                    Some("zone"),
                ),
                ("serverless.lease.ttl_millis", Some("3000")),
                ("serverless.copies.holder.enabled", Some("true")),
                ("serverless.wal.node_log.quorum.replica.workers", Some("2")),
                (
                    "serverless.wal.node_log.quorum.ack_timeout_millis",
                    Some("1000"),
                ),
                ("serverless.wal.node_log.quorum.enabled", Some("true")),
                (
                    "serverless.wal.node_log.quorum.replica.enabled",
                    Some("true"),
                ),
            ],
            &mut buf,
        )
        .unwrap();
    let copies = root.join(format!("copies-{id}")).display().to_string();
    let root = root.join("store").display().to_string();
    let lookup = |key: &str| match key {
        "OSS_LOCAL_COPY_DIR" => Some(copies.clone()),
        "OSS_LOCAL_COPY_BYTES" => Some("16777216".to_owned()),
        "OSS_LOCAL_COPY_MAX_EXTENTS" => Some("1000".to_owned()),
        "OSS_NODE_ID" => Some(id.to_owned()),
        "OSS_NODE_ATTR_ZONE" => Some(zone.to_owned()),
        "OSS_STORE" => Some("fs".to_owned()),
        "OSS_FS_ROOT" => Some(root.clone()),
        "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => Some("127.0.0.1:0".to_owned()),
        "OSS_CLUSTER_SETTINGS_POLL_MS" => Some("100".to_owned()),
        "OSS_JANITOR_EVERY_MS" => Some("200".to_owned()),
        _ => None,
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

/// Bulks one document into `index` until it is taken or 60 s pass.
fn bulk_until(node: &Node, index: &str) -> (bool, String) {
    let deadline = Instant::now()
        .checked_add(Duration::from_secs(60))
        .expect("a near instant");
    loop {
        let (taken, text) = bulk(node, index);
        if taken || Instant::now() > deadline {
            return (taken, text);
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

// docs/specs/ebs-accept AC-1, AC-2
#[test]
fn an_ebs_shard_does_not_open_while_an_old_build_is_alive() {
    let dir = TempDir::new("ebs-accept-open");
    std::fs::create_dir_all(dir.path().join("store")).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(dir.path().join("store")).unwrap());
    let n1 = zoned(&store, dir.path(), "n1", "az1");
    let rest = [
        zoned(&store, dir.path(), "n2", "az2"),
        zoned(&store, dir.path(), "n3", "az3"),
    ];
    switch(&n1, true);
    let (status, text) = create_until(&n1, "first", EBS, 200);
    assert_eq!(status, 200, "{text}");
    let (status, text) = create_until(&n1, "second", EBS, 200);
    assert_eq!(status, 200, "{text}");
    let (taken, text) = bulk_until(&n1, "first");
    assert!(taken, "{text}");

    plant_old_member(&store);
    let (status, text) = create_until(&n1, "third", EBS, 501);
    assert_eq!(status, 501, "the members now hold the old build: {text}");
    assert!(text.contains("[old]"), "{text}");
    // Every node's view of the members holds the old build before a shard
    // is opened: the writer of `second` may be any of them.
    // Each try a new name: one taken before the view moved stays created.
    for (i, node) in rest.iter().enumerate() {
        let deadline = Instant::now() + Duration::from_secs(30);
        for attempt in 0.. {
            let made = support::request(
                node.addr(),
                "PUT",
                &format!("/third-{i}-{attempt}"),
                Some(EBS.as_bytes()),
            );
            if made.status == 501 {
                break;
            }
            assert!(Instant::now() < deadline, "{}", made.text());
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    // Off is always taken; on is refused while the old build is alive.
    switch(&n1, false);
    let again = support::request(
        n1.addr(),
        "PUT",
        "/_cluster/settings",
        Some(br#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#),
    );
    assert_eq!(again.status, 400, "{}", again.text());
    assert!(again.text().contains("node [old]"), "{}", again.text());
    let read = support::request(n1.addr(), "GET", "/_cluster/settings?flat_settings", None);
    assert!(
        read.text()
            .contains(r#""serverless.storage.ebs.enabled":"false""#),
        "still off: {}",
        read.text()
    );
    let (taken, text) = bulk(&n1, "second");
    assert!(!taken, "{text}");
    assert!(text.contains("is on node disks and node [old]"), "{text}");
    let (taken, text) = bulk(&n1, "first");
    assert!(taken, "a shard open already keeps serving: {text}");
}

/// The number after `"key":` in `text`, when there is one.
fn count(text: &str, key: &str) -> Option<u64> {
    let at = text.find(&format!("\"{key}\":"))? + key.len() + 3;
    text[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

/// The shards node `node`'s holdings record names.
fn recorded(root: &Path, node: &str) -> Vec<String> {
    let state = oss_blob::state::BlobState::new(Arc::new(FsStore::new(root).unwrap()));
    let mut found = Vec::new();
    oss_cluster::holdings::Holdings::read(&state, "", node, &mut |s| found.push(s.to_owned()))
        .unwrap();
    found
}

// docs/specs/ebs-accept AC-6
#[test]
fn the_writer_of_an_ebs_shard_keeps_and_records_its_own_copy() {
    let dir = TempDir::new("ebs-accept-own");
    std::fs::create_dir_all(dir.path().join("store")).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(dir.path().join("store")).unwrap());
    let ids = ["n1", "n2", "n3"];
    let nodes = [
        zoned(&store, dir.path(), ids[0], "az1"),
        zoned(&store, dir.path(), ids[1], "az2"),
        zoned(&store, dir.path(), ids[2], "az3"),
    ];
    switch(&nodes[0], true);
    let (status, text) = create_until(&nodes[0], "own", EBS, 200);
    assert_eq!(status, 200, "{text}");
    let (taken, text) = bulk_until(&nodes[0], "own");
    assert!(taken, "{text}");
    let got = support::request(nodes[0].addr(), "GET", "/own/_settings", None).text();
    let at = got.find(r#""uuid":""#).expect("uuid") + 8;
    let uuid = got[at..].split('"').next().expect("closed").to_owned();
    let deadline = Instant::now() + Duration::from_secs(60);
    let writer = loop {
        let _ = support::request(nodes[0].addr(), "POST", "/own/_refresh", None);
        let kept = (0..3).find(|i| {
            let stats = support::request(
                nodes[*i].addr(),
                "GET",
                "/_nodes/_local/stats/serverless_copies",
                None,
            )
            .text();
            // Kept, and after its swap its older sets let go of.
            count(&stats, "own_kept").is_some_and(|n| n > 0)
                && count(&stats, "own_released").is_some_and(|n| n > 0)
        });
        if let Some(i) = kept {
            break i;
        }
        assert!(Instant::now() < deadline, "no writer kept its own copy");
        std::thread::sleep(Duration::from_millis(200));
    };
    let lines = recorded(&dir.path().join("store"), ids[writer]);
    assert!(
        lines.iter().any(|l| l == &format!("{uuid}/0")),
        "the writer's own copy is in its holdings record: {lines:?}"
    );
}

/// The object after `"name":` in `text`, up to its matching brace.
fn part<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let at = text.find(&format!("\"{name}\":{{"))? + name.len() + 3;
    let mut depth = 0usize;
    for (i, c) in text[at..].char_indices() {
        match c {
            '{' => depth += 1,
            '}' if depth == 1 => return Some(&text[at..=at + i]),
            '}' => depth -= 1,
            _ => {}
        }
    }
    None
}

// docs/specs/ebs-accept AC-6
#[test]
fn holders_copy_an_ebs_commit_from_the_writer_with_no_object_store_get() {
    let dir = TempDir::new("ebs-accept-peers");
    std::fs::create_dir_all(dir.path().join("store")).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(dir.path().join("store")).unwrap());
    let nodes = [
        zoned(&store, dir.path(), "n1", "az1"),
        zoned(&store, dir.path(), "n2", "az2"),
        zoned(&store, dir.path(), "n3", "az3"),
    ];
    switch(&nodes[0], true);
    let (status, text) = create_until(&nodes[0], "peers", EBS, 200);
    assert_eq!(status, 200, "{text}");
    let (taken, text) = bulk_until(&nodes[0], "peers");
    assert!(taken, "{text}");
    let deadline = Instant::now() + Duration::from_secs(60);
    let stats = |i: usize| {
        support::request(
            nodes[i].addr(),
            "GET",
            "/_nodes/_local/stats/serverless_copies",
            None,
        )
        .text()
    };
    let (holder, text) = loop {
        let _ = support::request(nodes[0].addr(), "POST", "/peers/_refresh", None);
        let copied = (0..3).map(|i| (i, stats(i))).find(|(_, text)| {
            let confirmed = part(text, "holder").and_then(|h| count(h, "confirmed"));
            let read = part(text, "peer_hold").and_then(|p| count(p, "calls"));
            confirmed.is_some_and(|n| n > 0) && read.is_some_and(|n| n > 0)
        });
        if let Some(found) = copied {
            break found;
        }
        assert!(
            Instant::now() < deadline,
            "no holder confirmed a copy read from its sources: {:?}",
            (0..3).map(stats).collect::<Vec<_>>()
        );
        std::thread::sleep(Duration::from_millis(200));
    };
    let answers = part(&text, "holder").expect("holder part");
    assert_eq!(count(answers, "gets"), Some(0), "node {holder}: {answers}");
    assert_eq!(count(answers, "no_peer_copy"), Some(0), "{answers}");
    let read = part(&text, "peer_hold").expect("peer_hold part");
    assert!(count(read, "bytes").is_some_and(|n| n > 0), "{read}");
    assert_eq!(count(read, "exhausted"), Some(0), "{read}");
}
