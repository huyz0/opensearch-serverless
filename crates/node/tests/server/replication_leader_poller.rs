//! docs/specs/replication AC-23 through booted nodes: two follower nodes
//! that follow members of one leader bucket pull it from the bucket's
//! poller, so the leader bucket is read once a round between them rather
//! than once a round on each; with the poller gone the other node reads
//! for itself and keeps its follows in step.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::emulator::http::S3Server;
use oss_blob::{BlobStore, Credentials, Emulator};
use oss_node::boot::{Node, NodeConfig, start};
use oss_node::writer::migrate::bucket;

use crate::replication_follow::{call, json, start_follow, wait_status};
use crate::replication_leader_bucket::{
    BUCKET, boot, bucket_of, bucket_reads, index_docs, wait_count_within,
};

const LEADERS: [&str; 6] = ["l0", "l1", "l2", "l3", "l4", "l5"];

/// Follower node `id` on `server` under `foll/`, learning its live members
/// within a second.
fn boot_follower(server: &S3Server, id: &str) -> Node {
    let endpoint = server.endpoint();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "s3",
                "OSS_BASE" => "foll/",
                "OSS_S3_ENDPOINT" => endpoint.as_str(),
                "OSS_S3_BUCKET" => BUCKET,
                "OSS_S3_REGION" => "us-east-1",
                "OSS_S3_ACCESS_KEY" => "replaccess",
                "OSS_S3_SECRET_KEY" => "replsecret",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_REPLICATION_REMOTE_ROOTS" => "replbucket/lead/",
                "OSS_JANITOR_EVERY_MS" => "100",
                "OSS_LEASE_TTL_MS" => "3000",
                "OSS_LEASE_REFRESH_MS" => "1000",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

/// The leases `store` holds under `foll/` for `ids`.
fn leases(store: &Emulator, ids: &[&str]) -> Vec<oss_format::NodeLease> {
    let mut buf = vec![0u8; 1 << 16];
    ids.iter()
        .map(|id| {
            let key = oss_format::lease_key("foll/", id).expect("key");
            let read = store
                .read_register(&key, &mut buf)
                .expect("reads")
                .expect("a lease");
            oss_format::NodeLease::parse(&buf[..read.len]).expect("parses")
        })
        .collect()
}

/// The node of `leases` ranked first for `role`.
fn first_for(role: &str, leases: &[oss_format::NodeLease]) -> String {
    oss_cluster::placement::reapers_for(role, leases.iter(), 1)
        .first()
        .expect("a node")
        .to_string()
}

#[test]
fn follower_nodes_of_one_leader_bucket_pull_it_from_its_poller() {
    let store = Arc::new(Emulator::new(1 << 28, 13));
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
    let mapping = r#"{"settings":{"index.serverless.bucket_group":"acme"},"mappings":{"properties":{"n":{"type":"integer"}}}}"#;
    for index in LEADERS {
        let r = call(&leader, "PUT", &format!("/{index}"), Some(mapping));
        assert_eq!(r.status, 200, "{}", r.text());
        index_docs(&leader, index, 0, 4);
    }
    let shared = bucket_of(&store, "l0");
    for index in LEADERS {
        assert_eq!(bucket_of(&store, index), shared, "{index}");
    }

    let nodes = [boot_follower(&server, "f1"), boot_follower(&server, "f2")];
    let body = format!(
        "{{\"persistent\":{{\"cluster.remote.east.store.type\":\"s3\",\
         \"cluster.remote.east.store.bucket\":\"{BUCKET}\",\
         \"cluster.remote.east.store.prefix\":\"lead/\",\
         \"serverless.replication.poll_millis\":1000,\
         \"serverless.replication.idle_max_millis\":1000}}}}"
    );
    let r = call(&nodes[0], "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    // Both nodes read the settings and learn both live members.
    std::thread::sleep(Duration::from_secs(12));
    for index in LEADERS {
        let r = start_follow(&nodes[0], &format!("{index}-copy"), "east", index);
        assert_eq!(r.status, 200, "{}", r.text());
    }
    for index in LEADERS {
        wait_status(&nodes[0], &format!("{index}-copy"), "SYNCING");
    }
    // A write to each leader reaches its follower: each follow is held.
    for index in LEADERS {
        index_docs(&leader, index, 4, 5);
    }
    for index in LEADERS {
        wait_count_within(
            &nodes[0],
            &format!("{index}-copy"),
            5,
            Duration::from_secs(120),
        );
    }

    // The follows are served on both nodes, so each pulls.
    let live = leases(&store, &["f1", "f2"]);
    let servers: std::collections::BTreeSet<String> = LEADERS
        .iter()
        .map(|index| {
            let b = bucket::bucket_of(&format!("{index}-copy"), bucket::DEFAULT_BUCKETS);
            first_for(&format!("replication-bucket-{b}"), &live)
        })
        .collect();
    assert_eq!(servers.len(), 2, "both nodes serve follows: {servers:?}");

    // Quiet: the poller reads the bucket once a one-second round for both
    // nodes, where each node reading for itself would be two a round. A
    // pull that comes while the poller's own read runs is told to read for
    // itself, as designed (a loaded machine makes that likelier): such
    // reads are counted apart and taken off; a node reading for any other
    // reason is a failure.
    std::thread::sleep(Duration::from_secs(3));
    let fallbacks = |nodes: &[Node; 2]| {
        nodes.iter().fold((0, 0), |(busy, other), node| {
            let (b, o) = node.leader_poll_fallbacks();
            (busy + b, other + o)
        })
    };
    let (before, at, (busy_before, other_before)) =
        (bucket_reads(&store), Instant::now(), fallbacks(&nodes));
    std::thread::sleep(Duration::from_secs(10));
    let (busy_after, other_after) = fallbacks(&nodes);
    let busy = busy_after.saturating_sub(busy_before);
    let other = other_after.saturating_sub(other_before);
    let reads = bucket_reads(&store)
        .saturating_sub(before)
        .saturating_sub(busy);
    let rounds = at.elapsed().as_millis().div_ceil(1000) as u64;
    let window =
        format!("six follows of one leader bucket on two nodes over {rounds} one-second rounds");
    assert_eq!(
        other, 0,
        "a node read the bucket itself while its poller was up"
    );
    // The poller's own reads, and apart the reads it sent back while busy:
    // each row is a ceiling, so together they still cap the bucket's GETs.
    oss_testkit::budget::check("replication.poll.leader_poller.gets", reads, &window);
    oss_testkit::budget::check("replication.poll.leader_poller.busy.gets", busy, &window);
    assert!(reads >= 5, "the poller still reads: {reads} reads");

    // The poller goes: the other node reads for itself, then polls, and
    // every follow keeps in step.
    let poller = first_for(&format!("replication-leader-east-{shared}"), &live);
    let [f1, f2] = nodes;
    let survivor = if poller == "f1" {
        drop(f1);
        f2
    } else {
        drop(f2);
        f1
    };
    for index in LEADERS {
        index_docs(&leader, index, 5, 7);
    }
    for index in LEADERS {
        wait_count_within(
            &survivor,
            &format!("{index}-copy"),
            7,
            Duration::from_secs(120),
        );
    }
    let r = call(&survivor, "GET", "/l0-copy/_count", None);
    assert_eq!(json(&r)["count"], 7);
}
