//! docs/specs/replication AC-22 through booted nodes: a node that follows
//! several members of one leader bucket reads the bucket once a round for
//! all of them, and a member that publishes is copied from that read while
//! the others cost nothing more. Both deployments share one S3 emulator
//! under different bases, so the leader bucket's reads are counted by key.
//! The leader poller is off here, so the node reads the bucket itself; the
//! poller's own test is `replication_leader_poller`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::emulator::http::S3Server;
use oss_blob::{Credentials, Emulator, S3Op};
use oss_node::boot::{Node, NodeConfig, start};

use crate::replication_follow::{call, json, start_follow, wait_count, wait_status};

pub(crate) const BUCKET: &str = "replbucket";

/// A node on `server` under `base`, with buckets on for a leader.
pub(crate) fn boot(server: &S3Server, base: &str, buckets: bool) -> Node {
    let endpoint = server.endpoint();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "s3",
                "OSS_BASE" => base,
                "OSS_S3_ENDPOINT" => endpoint.as_str(),
                "OSS_S3_BUCKET" => BUCKET,
                "OSS_S3_REGION" => "us-east-1",
                "OSS_S3_ACCESS_KEY" => "replaccess",
                "OSS_S3_SECRET_KEY" => "replsecret",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_BUCKETS_ENABLED" if buckets => "true",
                "OSS_REPLICATION_REMOTE_ROOTS" if !buckets => "replbucket/lead/",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// Writes documents `from..to` into `index` and flushes it.
pub(crate) fn index_docs(node: &Node, index: &str, from: u32, to: u32) {
    let mut bulk = String::new();
    for n in from..to {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    let r = call(node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
    let r = call(node, "POST", &format!("/{index}/_flush"), None);
    assert_eq!(r.status, 200, "{}", r.text());
}

/// The bucket `index` is a member of, from its descriptor in `store`.
pub(crate) fn bucket_of(store: &Emulator, index: &str) -> String {
    use oss_blob::BlobStore;
    let key = oss_format::descriptor_key("lead/", index).expect("key");
    let mut buf = vec![0u8; 1 << 16];
    let read = store
        .read_register(&key, &mut buf)
        .expect("reads")
        .expect("exists");
    let oss_format::DescriptorRecord::Index(record) =
        oss_format::DescriptorRecord::parse(&buf[..read.len]).expect("descriptor")
    else {
        panic!("an index");
    };
    record.bucket.expect("a bucket member").to_string()
}

/// Waits until `index` counts `want`, for at most `within`.
pub(crate) fn wait_count_within(node: &Node, index: &str, want: u64, within: Duration) {
    let started = Instant::now();
    loop {
        let r = call(node, "GET", &format!("/{index}/_count"), None);
        if r.status == 200 && json(&r)["count"] == want {
            return;
        }
        assert!(started.elapsed() < within, "{index}: {}", r.text());
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The state of `follower`'s registry entry on the follower's base `foll/`.
pub(crate) fn paused_entry(
    store: &Emulator,
    follower: &str,
) -> Option<oss_node::writer::migrate::bucket::State> {
    use oss_node::writer::migrate::bucket;
    let root = bucket::replications("foll/");
    let count = bucket::count(store, &root).expect("count");
    bucket::scan_unended(store, &root, bucket::bucket_of(follower, count))
        .expect("scans")
        .into_iter()
        .find(|e| e.id == follower)
        .map(|e| e.state)
}

/// GETs of the leader's bucket manifests so far.
pub(crate) fn bucket_reads(store: &Emulator) -> u64 {
    store.requests_under(S3Op::Get, "lead/buckets/")
}

#[test]
fn followers_of_one_leader_bucket_share_a_read_a_round() {
    let store = Arc::new(Emulator::new(1 << 28, 11));
    let server = S3Server::start(
        Arc::clone(&store),
        BUCKET,
        "us-east-1",
        Credentials::new("replaccess", "replsecret"),
    )
    .expect("the S3 front end");
    let leader = boot(&server, "lead/", true);
    let r = call(
        &leader,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.wal.node_log.commits.checkpoint_millis":1000}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    // One bucket group: the three join one bucket.
    let mapping = r#"{"settings":{"index.serverless.bucket_group":"acme"},"mappings":{"properties":{"n":{"type":"integer"}}}}"#;
    for index in ["one", "two", "three"] {
        let r = call(&leader, "PUT", &format!("/{index}"), Some(mapping));
        assert_eq!(r.status, 200, "{}", r.text());
        index_docs(&leader, index, 0, 4);
    }
    let shared = bucket_of(&store, "one");
    assert_eq!(bucket_of(&store, "two"), shared);
    assert_eq!(bucket_of(&store, "three"), shared);

    let node = boot(&server, "foll/", false);
    let body = format!(
        "{{\"persistent\":{{\"cluster.remote.east.store.type\":\"s3\",\
         \"cluster.remote.east.store.bucket\":\"{BUCKET}\",\
         \"cluster.remote.east.store.prefix\":\"lead/\",\
         \"serverless.replication.poll_millis\":1000,\
         \"serverless.replication.idle_max_millis\":1000,\
         \"serverless.replication.leader_poller\":false}}}}"
    );
    let r = call(&node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    // The node learns its live members from its dead-log pass, about 20 s
    // after boot here: a follow started before then waits for its server.
    std::thread::sleep(Duration::from_secs(30));
    for index in ["one", "two", "three"] {
        let r = start_follow(&node, &format!("{index}-copy"), "east", index);
        assert_eq!(r.status, 200, "{}", r.text());
    }
    for index in ["one", "two", "three"] {
        wait_status(&node, &format!("{index}-copy"), "SYNCING");
        wait_count(&node, &format!("{index}-copy"), 4);
    }
    // A write to each leader reaches its follower: the node's worker holds
    // all three (a node that does not know its live members yet serves no
    // registry bucket until its backstop read).
    for index in ["one", "two", "three"] {
        index_docs(&leader, index, 4, 5);
    }
    for index in ["one", "two", "three"] {
        wait_count_within(&node, &format!("{index}-copy"), 5, Duration::from_secs(120));
    }

    // Quiet: one read of the bucket a round for the three follows, a round
    // a second, where a read each would be three. (A follower manifest is
    // read through the node's shard state, not counted here: that an
    // unchanged member reads none is the meta tests'.)
    std::thread::sleep(Duration::from_secs(3));
    let (before, at) = (bucket_reads(&store), Instant::now());
    std::thread::sleep(Duration::from_secs(10));
    let reads = bucket_reads(&store) - before;
    let rounds = at.elapsed().as_millis().div_ceil(1000) as u64;
    oss_testkit::budget::check(
        "replication.poll.bucket.gets",
        reads,
        &format!("three follows of one leader bucket over {rounds} one-second rounds"),
    );
    assert!(reads >= 5, "the worker still polls: {reads} reads");

    // One member publishes: its follower copies it from the shared read.
    index_docs(&leader, "two", 5, 9);
    wait_count(&node, "two-copy", 9);
    wait_count(&node, "one-copy", 5);
    wait_count(&node, "three-copy", 5);

    // A member the bucket no longer names pauses its own follow only.
    drop(leader);
    let key = oss_format::bucket_manifest_key("lead/", &shared).expect("key");
    let mut buf = vec![0u8; 1 << 20];
    let read = oss_blob::BlobStore::read_register(&*store, &key, &mut buf)
        .expect("reads")
        .expect("a manifest");
    let three = uuid_of(&store, "three");
    let manifest = oss_format::BucketManifest::parse(&buf[..read.len]).expect("parses");
    let value = manifest.without_member(&three).encode().expect("encodes");
    oss_blob::BlobStore::swap_register(&*store, &key, read.generation, &value).expect("swaps");
    // A follow that cannot go on is paused, as stock's is, to be resumed.
    let paused = wait_status(&node, "three-copy", "PAUSED");
    let reason = paused["reason"].as_str().unwrap_or_default();
    assert!(reason.starts_with("AutoPaused: "), "{paused}");
    assert!(reason.contains("not a member"), "{paused}");
    // Its entry is marked paused, so no read of the registry reads its
    // record; a resume tries it again, and it pauses again. The stream
    // writes the record before it marks the entry, so the mark may land
    // just after the status shows the pause.
    let started = Instant::now();
    while paused_entry(&store, "three-copy")
        != Some(oss_node::writer::migrate::bucket::State::Paused)
    {
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "entry still {:?}",
            paused_entry(&store, "three-copy")
        );
        std::thread::sleep(Duration::from_millis(100));
    }
    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/three-copy/_resume",
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let again = wait_status(&node, "three-copy", "PAUSED");
    assert!(
        again["reason"].to_string().contains("not a member"),
        "{again}"
    );
    for index in ["one", "two"] {
        assert_eq!(
            crate::replication_follow::status(&node, &format!("{index}-copy"))["status"],
            "SYNCING"
        );
    }
}

/// The uuid of leader index `index`, from its descriptor in `store`.
pub(crate) fn uuid_of(store: &Emulator, index: &str) -> String {
    use oss_blob::BlobStore;
    let key = oss_format::descriptor_key("lead/", index).expect("key");
    let mut buf = vec![0u8; 1 << 16];
    let read = store
        .read_register(&key, &mut buf)
        .expect("reads")
        .expect("exists");
    let oss_format::DescriptorRecord::Index(record) =
        oss_format::DescriptorRecord::parse(&buf[..read.len]).expect("descriptor")
    else {
        panic!("an index");
    };
    record.uuid.to_string()
}
