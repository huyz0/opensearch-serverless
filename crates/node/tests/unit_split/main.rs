//! Unit splits of an adaptive index a node writes, while writes go on, on
//! real nodes over the emulated S3 front end: asked for through REST
//! (`mover`), and started by size (`trigger`).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: ids and request counts here are small test numbers; an overflow
// panics the test in a debug build, which fails it.
#![allow(clippy::arithmetic_side_effects)]

#[path = "../suite_rig/mod.rs"]
mod suite_rig;

mod evidence;
mod mover;
mod trigger;

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use oss_blob::S3Op;
use oss_cluster::routing::{UnitLayout, routing_hash};
use suite_rig::Cluster;

fn create(cluster: &Cluster, slot: usize, index: &str) {
    let made = cluster.call(
        slot,
        "PUT",
        &format!("/{index}"),
        Some(r#"{"settings":{"index.serverless.shard_mode":"adaptive"}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
}

/// Allows unit splits in the cluster register.
fn allow_splits(cluster: &Cluster, slot: usize) {
    put_settings(cluster, slot, r#"{"serverless.split.enabled":"true"}"#);
}

/// Writes `persistent` into the cluster register through `slot`.
fn put_settings(cluster: &Cluster, slot: usize, persistent: &str) {
    let put = cluster.call(
        slot,
        "PUT",
        "/_cluster/settings",
        Some(&format!(r#"{{"persistent":{persistent}}}"#)),
    );
    assert_eq!(put.status, 200, "{}", put.text());
}

/// The routing a test document `w{n}` is written with: its id, or `r{n}`
/// for every third.
fn routing_of(n: u32) -> String {
    if n.is_multiple_of(3) {
        format!("r{n}")
    } else {
        format!("w{n}")
    }
}

/// Writes `w{n}` for each `n` of `ids` in one bulk through `slot`; true
/// when every item was acknowledged.
fn bulk(cluster: &Cluster, slot: usize, index: &str, ids: std::ops::Range<u32>) -> bool {
    let mut body = String::new();
    for n in ids {
        let routing = if n.is_multiple_of(3) {
            format!(",\"routing\":\"r{n}\"")
        } else {
            String::new()
        };
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"w{n}\"{routing}}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    // A stalled node can hold a write past the client's read timeout, and
    // the reply then has no head: not acknowledged, as a refusal is.
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cluster.call(slot, "POST", "/_bulk", Some(&body))
    }))
    .is_ok_and(|r| r.status == 200 && r.text().contains("\"errors\":false"))
}

/// Writes `w{n}` for each `n` of `ids` under the one routing value `same`.
fn bulk_same(cluster: &Cluster, index: &str, ids: std::ops::Range<u32>) {
    let mut body = String::new();
    for n in ids {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"w{n}\",\"routing\":\"same\"}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk", Some(&body));
    assert!(
        r.status == 200 && r.text().contains("\"errors\":false"),
        "{}",
        r.text()
    );
}

/// The unit of each hit of a search of `index`, by id.
fn hits(cluster: &Cluster, slot: usize, index: &str) -> Vec<(String, u32)> {
    let r = cluster.call(
        slot,
        "POST",
        &format!("/{index}/_search"),
        Some(r#"{"size":10000,"explain":true,"query":{"match_all":{}}}"#),
    );
    let text = r.text();
    assert_eq!(r.status, 200, "{text}");
    let mut out = Vec::new();
    for part in text.split(r#""_shard":"["#).skip(1) {
        let shard: u32 = part
            .split('[')
            .nth(1)
            .and_then(|s| s.split(']').next())
            .and_then(|s| s.parse().ok())
            .expect("a shard number");
        let id = part
            .split(r#""_id":""#)
            .nth(1)
            .and_then(|s| s.split('"').next())
            .expect("an id")
            .to_owned();
        out.push((id, shard));
    }
    out
}

fn shared_store(cluster: &Cluster) -> std::sync::Arc<dyn oss_blob::BlobStore> {
    let (endpoint, bucket, region, access, secret) = cluster.store();
    std::sync::Arc::new(
        oss_blob::S3Store::new(oss_blob::S3Config::new(
            &endpoint,
            bucket,
            region,
            oss_blob::Credentials::new(access, secret),
        ))
        .expect("a store"),
    )
}

fn layout_of(store: &std::sync::Arc<dyn oss_blob::BlobStore>, name: &str) -> UnitLayout {
    let descriptors = oss_meta::DescriptorStore::new(
        std::sync::Arc::clone(store),
        "",
        oss_meta::DeleteMode::Tombstone,
    )
    .expect("descriptors");
    let mut buf = vec![0u8; 1 << 20];
    let record = descriptors
        .get(name, &mut buf)
        .expect("reads")
        .expect("an index");
    UnitLayout::parse(record.unit_layout.expect("a layout")).expect("layout")
}

/// The ids acknowledged by writers running until `stop`, `batch` at a time
/// from `first`, through `slot`.
struct Writes {
    acked: Mutex<Vec<u32>>,
    refused: Mutex<Vec<u32>>,
    stop: AtomicBool,
}

impl Writes {
    fn new() -> Self {
        Self {
            acked: Mutex::new(Vec::new()),
            refused: Mutex::new(Vec::new()),
            stop: AtomicBool::new(false),
        }
    }

    /// Writes until stopped, or for at most two minutes, so a test that
    /// fails before it stops them ends.
    fn run(&self, cluster: &Cluster, slot: usize, index: &str, first: u32) {
        let mut at = first;
        let started = std::time::Instant::now();
        while !self.stop.load(Ordering::Relaxed)
            && started.elapsed() < std::time::Duration::from_secs(120)
        {
            if bulk(cluster, slot, index, at..at + 10) {
                self.acked.lock().expect("acked").extend(at..at + 10);
            } else {
                self.refused.lock().expect("refused").push(at);
            }
            at += 10;
        }
    }

    fn acked(&self) -> Vec<u32> {
        self.acked.lock().expect("acked").clone()
    }
}

/// Every acknowledged id is found once, in the live unit its routing
/// names, and nothing is found twice.
fn assert_all_once(
    cluster: &Cluster,
    slot: usize,
    index: &str,
    layout: &UnitLayout,
    acked: &[u32],
) {
    let found = hits(cluster, slot, index);
    let mut by_id: BTreeMap<String, Vec<u32>> = BTreeMap::new();
    for (id, unit) in &found {
        by_id.entry(id.clone()).or_default().push(*unit);
    }
    for (id, units) in &by_id {
        assert_eq!(units.len(), 1, "{id} found in {units:?}");
        let n: u32 = id[1..].parse().expect("a test id");
        let hash = routing_hash(&routing_of(n));
        let unit = layout
            .units()
            .iter()
            .find(|u| u.covers(hash))
            .expect("a live unit covers it");
        assert_eq!(units[0], unit.id, "{id} in the unit its routing names");
    }
    for n in acked {
        assert!(
            by_id.contains_key(&format!("w{n}")),
            "acknowledged w{n} is lost"
        );
    }
}

fn gets(cluster: &Cluster) -> u64 {
    [S3Op::Get, S3Op::GetRange, S3Op::Head]
        .into_iter()
        .map(|op| cluster.sent(op))
        .sum()
}
