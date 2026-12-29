//! docs/specs/ebs-peer-reads AC-10: in a booted three-node fleet in one
//! zone, a node opening a shard copies its extents from the holder that
//! confirmed the writer's commit, over the transport, instead of S3.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

fn node(id: &str, root: &Path, copies: &Path, packs: bool) -> Node {
    let packs = if packs { "true" } else { "false" };
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LOCAL_COPY_DIR" => &copies,
                "OSS_LOCAL_COPY_BYTES" => "16777216",
                "OSS_LOCAL_COPY_MAX_EXTENTS" => "1000",
                "OSS_REFRESH_VISIBILITY" => "owner",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                "OSS_NODE_ATTR_ZONE" => "az1",
                "OSS_NODE_PACKS" => packs,
                _ => return None,
            }
            .to_owned(),
        )
    };
    let config = seed::node_config(lookup);
    start(&config).expect("starts")
}

/// The cluster's copy settings, in the register every node reads at start.
fn seed(root: &Path, peer_reads: &str, extra: &[(&str, &str)]) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    let mut pairs = vec![
        ("serverless.copies.holder.enabled", Some("true")),
        // The host's own disk may be past stock's marks; placement
        // by disk class has tests of its own.
        (
            "cluster.routing.allocation.disk.threshold_enabled",
            Some("false"),
        ),
        ("serverless.copies.publish_gate", Some("enforce")),
        ("serverless.copies.min", Some("2")),
        ("serverless.copies.min_zones", Some("1")),
        ("serverless.copies.confirm_timeout_millis", Some("2000")),
        ("serverless.copies.peer_reads", Some(peer_reads)),
    ];
    pairs.extend(extra.iter().map(|(k, v)| (*k, Some(*v))));
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(&pairs, &mut buf)
        .unwrap();
}

/// Asks `what` until it answers true, for at most `secs` seconds.
fn until(secs: u64, mut what: impl FnMut() -> bool) -> bool {
    let end = Instant::now()
        .checked_add(Duration::from_secs(secs))
        .expect("a near instant");
    loop {
        if what() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The node's `serverless_copies` stats section, as text.
fn copies_stats(node: &Node) -> String {
    support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text()
}

/// The extents node `node` copied from a peer, per its stats.
fn from_peers(node: &Node) -> u64 {
    let stats = copies_stats(node);
    let Some(at) = stats.find(r#""peer_reads":{"#) else {
        return 0;
    };
    let rest = &stats[at..];
    let Some(field) = rest.find(r#""extents":"#) else {
        return 0;
    };
    rest[field.saturating_add(r#""extents":"#.len())..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

/// Whether the copies under `copies` hold any extent file, at any depth.
fn copied(copies: &Path) -> bool {
    fn any_file(dir: &Path) -> bool {
        std::fs::read_dir(dir).is_ok_and(|entries| {
            entries.flatten().any(|e| {
                e.metadata().is_ok_and(|m| {
                    (m.is_file() && m.len() > 0) || (m.is_dir() && any_file(&e.path()))
                })
            })
        })
    }
    any_file(&copies.join("extents.v2"))
}

/// Starts three nodes, writes one document, publishes it once a holder
/// keeps a copy, and searches it on every node.
fn fleet(name: &str, peer_reads: &str) -> (TempDir, Vec<Node>) {
    fleet_with(name, (peer_reads, &[]), true)
}

/// [`fleet`], with `extra` cluster settings and node packs on or off.
fn fleet_with(
    name: &str,
    (peer_reads, extra): (&str, &[(&str, &str)]),
    packs: bool,
) -> (TempDir, Vec<Node>) {
    let dir = TempDir::new(name);
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root, peer_reads, extra);
    let nodes: Vec<Node> = (1..=3)
        .map(|i| {
            let copies = dir.path().join(format!("copies-{i}"));
            node(&format!("n{i}"), &root, &copies, packs)
        })
        .collect();
    let addr = nodes[0].addr();
    assert_eq!(support::request(addr, "PUT", "/logs", None).status, 200);
    // Refused (503, too few holders) while this node does not see enough
    // others live yet: asked again until it is taken.
    let mut put = String::new();
    assert!(
        until(30, || {
            let r = support::request(addr, "PUT", "/logs/_doc/1", Some(br#"{"n":1}"#));
            put = r.text();
            (200..300).contains(&r.status)
        }),
        "{put}"
    );
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    assert!(
        until(30, || support::request(
            addr,
            "POST",
            "/logs/_refresh",
            None
        )
        .text()
            == ok),
        "the refresh published"
    );
    for node in &nodes {
        let found = support::request(node.addr(), "GET", "/logs/_search", None);
        assert!(found.text().contains(r#""_id":"1""#), "{}", found.text());
    }
    (dir, nodes)
}

// docs/specs/ebs-peer-reads AC-10, AC-7
#[test]
fn a_node_opening_a_shard_copies_it_from_the_holder() {
    let (_dir, nodes) = fleet("ebs-peer-reads-boot", "copies");
    assert!(
        // A node that does not hold the shard and finds a candidate copies
        // it from the one that does (a node whose view names no candidate
        // copies from S3).
        until(30, || nodes.iter().any(|n| from_peers(n) > 0)),
        "no extent from a peer: {:?}",
        nodes.iter().map(copies_stats).collect::<Vec<_>>()
    );
    // docs/specs/ebs-holder-copies AC-7: the holder's runs cover the runs
    // its own searches open, so it copies nothing again as a reader.
    let holder = nodes
        .iter()
        .find_map(|n| n.copy_stats().filter(|c| c.pin_syncs > 0))
        .expect("a holder");
    assert_eq!(holder.queued, 0, "{holder:?}");
    // docs/specs/ebs-extent-checksums AC-8: every run a reader copied, and
    // every file a holder copied, passed its files' own footers.
    for node in &nodes {
        let copies = node.copy_stats().expect("copies");
        assert_eq!((copies.corrupt, copies.failed), (0, 0), "{copies:?}");
        let peers = copies_stats(node);
        if copies.pin_syncs > 0 {
            // The holder ran no reader batch, so it shows no peer reads.
            assert!(!peers.contains("peer_reads"), "{peers}");
        } else {
            assert!(peers.contains(r#""corrupt":0"#), "{peers}");
        }
    }
    let copied: u64 = nodes
        .iter()
        .map(|n| n.copy_stats().map_or(0, |c| c.copied))
        .sum();
    assert!(copied >= 3, "{copied} extents copied");
}

// docs/specs/ebs-peer-reads AC-6
#[test]
fn with_peer_reads_off_no_node_asks_a_peer() {
    let (dir, nodes) = fleet("ebs-peer-reads-off", "off");
    // The two nodes that do not write the shard have copied it (from S3,
    // or held it for the writer) before the stats are read.
    let copiers = || {
        (1..=3)
            .filter(|i| copied(&dir.path().join(format!("copies-{i}"))))
            .count()
    };
    assert!(until(30, || copiers() >= 2), "{} nodes copied", copiers());
    for node in &nodes {
        let stats = copies_stats(node);
        assert!(!stats.contains("peer_reads"), "{stats}");
    }
}

/// Field `field` of the node's `read_through` stats, 0 when not shown.
fn read_through(node: &Node, field: &str) -> u64 {
    let stats = copies_stats(node);
    let Some(at) = stats.find(r#""read_through":{"#) else {
        return 0;
    };
    let rest = &stats[at..];
    let name = format!("\"{field}\":");
    let Some(found) = rest.find(&name) else {
        return 0;
    };
    rest[found.saturating_add(name.len())..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .unwrap_or(0)
}

// docs/specs/ebs-holder-routing AC-2, AC-8
#[test]
fn with_read_through_a_search_missing_its_copies_reads_from_the_holder() {
    // A node pack's key names no shard, so its reads go to S3 (counted
    // as `packs`): the shard's files are its own blobs here.
    // A reader's own copies paced to a crawl: its searches find nothing
    // local, so the race with its copier cannot go the other way.
    // Holders keep their own pace.
    let slow = [
        ("indices.recovery.max_bytes_per_sec", "1b"),
        ("indices.replication.max_bytes_per_sec", "1gb"),
    ];
    // A peer read past its 25 ms deadline (a busy host) is answered from
    // S3 and cools that peer for a minute, and in this fleet the writer
    // makes the only ask: such a fleet is started again, at most thrice.
    let mut stats = Vec::new();
    for attempt in 1..=3 {
        let name = format!("ebs-read-through-boot-{attempt}");
        let (_dir, nodes) = fleet_with(&name, ("read_through", &slow), false);
        // A node searching the shard without the copies read the missing
        // ranges from a peer holding them, over the transport.
        stats = nodes.iter().map(copies_stats).collect();
        let sum = |field| nodes.iter().map(|n| read_through(n, field)).sum::<u64>();
        if sum("hits") == 0 && sum("timed_out") > 0 {
            continue;
        }
        assert!(sum("hits") > 0, "no read from a peer: {stats:?}");
        for node in &nodes {
            let (asked, hits) = (read_through(node, "asked"), read_through(node, "hits"));
            assert!(hits <= asked, "{stats:?}");
            assert_eq!(read_through(node, "failed"), 0, "{stats:?}");
        }
        return;
    }
    panic!("every peer read ran past its deadline: {stats:?}");
}
