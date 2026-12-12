//! docs/specs/ebs-confirm-timeout AC-10: a holder sent more bytes than the
//! timeout covers at its pace is waited for, so the commit publishes on its
//! first round with nothing short, substituted or resent.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
// ARITH: a booted test's sizes and counts are small; an overflow panics it.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::FsStore;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

fn node(id: &str, root: &Path, copies: &Path) -> Node {
    let (root, copies) = (root.display().to_string(), copies.display().to_string());
    let lookup = |key: &str| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => &root,
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_LOCAL_COPY_DIR" => &copies,
                "OSS_LOCAL_COPY_BYTES" => "268435456",
                "OSS_REFRESH_VISIBILITY" => "owner",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

fn seed(root: &Path, pairs: &[(&str, Option<&str>)]) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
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

/// `n` documents of about 1 KiB of text no codec compresses much, as a
/// bulk body, ids from `first`.
fn bulk(first: u32, n: u32, state: &mut u64) -> String {
    let mut body = String::new();
    for id in first..first + n {
        let mut text = String::with_capacity(1024);
        while text.len() < 1024 {
            *state ^= *state << 13;
            *state ^= *state >> 7;
            *state ^= *state << 17;
            text.push_str(&format!("{state:016x}"));
        }
        body.push_str(&format!(
            "{{\"index\":{{\"_id\":\"{id}\"}}}}\n{{\"text\":\"{text}\"}}\n"
        ));
    }
    body
}

/// The bytes of every file under `dir`, at any depth.
fn bytes_under(dir: &Path) -> u64 {
    std::fs::read_dir(dir).map_or(0, |entries| {
        entries
            .flatten()
            .map(|e| match e.metadata() {
                Ok(m) if m.is_file() => m.len(),
                Ok(m) if m.is_dir() => bytes_under(&e.path()),
                _ => 0,
            })
            .sum()
    })
}

/// The number after `"key":` in `json`.
fn number(json: &str, key: &str) -> u64 {
    let at = json.find(&format!("\"{key}\":")).expect(key) + key.len() + 3;
    json[at..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .expect(key)
}

// docs/specs/ebs-confirm-timeout AC-10
#[test]
fn a_holder_sent_more_than_the_timeout_covers_is_waited_for() {
    let dir = TempDir::new("ebs-confirm-timeout");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    // Two copies in one zone, a 1.5 s timeout and a 256 KiB/s pace: a
    // holder copying over a MiB needs several times the timeout.
    seed(
        &root,
        &[
            ("serverless.copies.holder.enabled", Some("true")),
            ("serverless.copies.publish_gate", Some("enforce")),
            ("serverless.copies.min", Some("2")),
            ("serverless.copies.min_zones", Some("1")),
            ("serverless.copies.confirm_timeout_millis", Some("1500")),
            ("indices.replication.max_bytes_per_sec", Some("256kb")),
        ],
    );
    let writer = node("n1", &root, &dir.path().join("c1"));
    let holder = node("n2", &root, &dir.path().join("c2"));
    std::thread::sleep(Duration::from_secs(2));
    let addr = writer.addr();
    let one = br#"{"settings":{"number_of_shards":1}}"#;
    let created = support::request(addr, "PUT", "/big", Some(one));
    assert_eq!(created.status, 200, "{}", created.text());
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15;
    for b in 0..2 {
        let body = bulk(b * 1000, 1000, &mut state);
        let reply = support::request(addr, "POST", "/big/_bulk", Some(body.as_bytes()));
        assert_eq!(reply.status, 200, "{}", reply.text());
    }
    let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
    let started = Instant::now();
    let refresh = support::request(addr, "POST", "/big/_refresh", None).text();
    let took = started.elapsed();
    assert_eq!(refresh, ok, "published on the first round");
    let held = bytes_under(&dir.path().join("c2").join("extents.v2"));
    assert!(held > 1 << 20, "the holder copied {held} bytes");
    assert!(
        took > Duration::from_secs(2),
        "a copy at the pace outlasts the timeout: {took:?}"
    );
    let stats =
        support::request(addr, "GET", "/_nodes/_local/stats/serverless_copies", None).text();
    for key in ["short", "substitutes", "resent_whole", "busy"] {
        assert_eq!(number(&stats, key), 0, "{key}: {stats}");
    }
    assert!(number(&stats, "enough") >= 1, "{stats}");
    // docs/specs/ebs-extent-checksums AC-8: every file the holder copied
    // passed its own footer's check.
    let copies = holder.copy_stats().expect("copies");
    assert!(copies.copied > 0, "{copies:?}");
    assert_eq!((copies.corrupt, copies.failed), (0, 0), "{copies:?}");
}
