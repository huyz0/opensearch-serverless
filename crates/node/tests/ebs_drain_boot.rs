//! docs/specs/ebs-drain AC-12: a booted holder asked to drain has another
//! node keep what it holds, lets its copies go, and only then answers
//! `drained`; the drain routes say how far it is.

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
                "OSS_LOCAL_COPY_BYTES" => "16777216",
                "OSS_LOCAL_COPY_MAX_EXTENTS" => "1000",
                "OSS_REFRESH_VISIBILITY" => "owner",
                "OSS_DRAIN_SETTLE_MS" => "500",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let config = seed::node_config(lookup);
    start(&config).expect("starts")
}

/// The cluster's copy settings, in the register every node reads at start.
fn seed(root: &Path) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[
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
                // Renewed every 2 s, so a lease says a drain's phase soon.
                ("serverless.lease.ttl_millis", Some("6000")),
            ],
            &mut buf,
        )
        .unwrap();
}

/// Whether the local copies under `copies` pin any shard.
fn pins(copies: &Path) -> bool {
    std::fs::read_dir(copies.join("pins.v2")).is_ok_and(|dir| {
        dir.flatten()
            .any(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
    })
}

/// The shards node `id`'s holdings record names.
fn recorded(root: &Path, id: &str) -> Vec<String> {
    let state = oss_blob::state::BlobState::new(Arc::new(FsStore::new(root).unwrap()));
    let mut found = Vec::new();
    oss_cluster::holdings::Holdings::read(&state, "", id, &mut |s| found.push(s.to_owned()))
        .unwrap();
    found.sort();
    found
}

/// What node `id`'s lease says of its drain.
fn lease_drain(root: &Path, id: &str) -> Option<oss_format::DrainPhase> {
    use oss_blob::BlobStore;
    let key = oss_format::lease_key("", id).ok()?;
    let mut buf = vec![0u8; oss_format::MAX_LEASE_BYTES];
    let read = FsStore::new(root)
        .ok()?
        .read_register(&key, &mut buf)
        .ok()??;
    oss_format::NodeLease::parse(buf.get(..read.len)?)
        .ok()?
        .drain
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

/// This process's threads named `ebs-drain`.
fn drain_threads() -> usize {
    std::fs::read_dir("/proc/self/task")
        .map(|tasks| {
            tasks
                .flatten()
                .filter(|t| {
                    std::fs::read_to_string(t.path().join("comm"))
                        .is_ok_and(|name| name.trim() == "ebs-drain")
                })
                .count()
        })
        .unwrap_or(0)
}

// docs/specs/ebs-drain AC-12
#[test]
fn a_drained_holder_hands_its_shard_to_another_node_before_it_answers_drained() {
    let dir = TempDir::new("ebs-drain-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let copies = [dir.path().join("copies-1"), dir.path().join("copies-2")];
    let mut nodes = vec![node("n1", &root, &copies[0]), node("n2", &root, &copies[1])];
    let addr = nodes[0].addr();
    // docs/specs/ebs-settings AC-6 and AC-7: the stock copy keys are
    // followed live; the drain below walks one shard at a time.
    assert_eq!(nodes[0].copy_rates(), Some((Some(128 << 20), 128 << 20)));
    let tune = concat!(
        r#"{"persistent":{"indices.recovery.max_bytes_per_sec":"40mb","#,
        r#""indices.replication.max_bytes_per_sec":"0","#,
        r#""cluster.routing.allocation.node_concurrent_outgoing_recoveries":1}}"#
    );
    let tuned = support::request(addr, "PUT", "/_cluster/settings", Some(tune.as_bytes()));
    assert_eq!(tuned.status, 200, "{}", tuned.text());
    let followed = Some((Some(40 << 20), 0));
    assert!(
        until(10, || nodes.iter().all(|n| n.copy_rates() == followed)),
        "{:?}",
        nodes[1].copy_rates()
    );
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
    // Published only once the other node keeps a copy; asked again until
    // the writer's view of the fleet names it.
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
    assert!(
        pins(&copies[0]) != pins(&copies[1]),
        "exactly one node holds"
    );
    let holder = usize::from(pins(&copies[1]));
    assert!(pins(&copies[holder]), "the holder pins the shard");
    assert!(!pins(&copies[1 - holder]), "the writer keeps no pins");
    let id = ["n1", "n2"][holder];
    assert_eq!(recorded(&root, id).len(), 1, "the holder's record names it");
    // docs/specs/ebs-open-items AC-4: its node stats count what it answered
    // and fetched, and its local copies' counters.
    let stats = support::request(
        nodes[holder].addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text();
    assert!(stats.contains(r#""holder":{"confirmed":"#), "{stats}");
    assert!(!stats.contains(r#""confirmed":0,"#), "{stats}");
    assert!(stats.contains(r#""local":{"rebuilt":"#), "{stats}");
    let writer = support::request(
        nodes[1 - holder].addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text();
    assert!(
        !writer.contains(r#""holder""#),
        "answered nothing: {writer}"
    );

    // Drained in the process that confirmed the copy, the holder waits out
    // the barrier its holder's confirmations set: nothing is let go.
    let first = nodes[holder].addr();
    let asked = support::request(first, "POST", "/_serverless/drain", None);
    assert!(
        asked.text().contains(r#""drained":false"#),
        "{}",
        asked.text()
    );
    std::thread::sleep(Duration::from_millis(1500));
    let waiting = support::request(first, "GET", "/_serverless/drain", None).text();
    assert!(waiting.contains(r#""phase":"barrier""#), "{waiting}");
    assert!(
        until(30, || lease_drain(&root, id)
            == Some(oss_format::DrainPhase::Evacuating)),
        "{:?}",
        lease_drain(&root, id)
    );
    assert!(pins(&copies[holder]), "still held");

    // The holder restarts on its disk: it holds the shard and has confirmed
    // nothing in this process, so its barrier passes at once.
    // docs/specs/ebs-open-items AC-3: dropping the node stops its drain,
    // which was waiting out the barrier on its thread.
    // Threads are counted through /proc, so on Linux only.
    let linux = cfg!(target_os = "linux");
    assert!(!linux || drain_threads() == 1, "the waiting drain runs");
    drop(nodes.remove(holder));
    assert!(
        !linux || until(5, || drain_threads() == 0),
        "the drain stopped with its node"
    );
    let again = node(id, &root, &copies[holder]);
    assert_eq!(
        lease_drain(&root, id),
        None,
        "a new process says nothing until asked"
    );
    let status = || support::request(again.addr(), "GET", "/_serverless/drain", None).text();
    assert!(status().contains(r#""drained":false"#), "{}", status());
    let asked = support::request(again.addr(), "POST", "/_serverless/drain", None);
    assert_eq!(asked.status, 200, "{}", asked.text());
    assert!(
        asked.text().contains(r#""drained":false"#),
        "{}",
        asked.text()
    );
    assert!(
        until(60, || status().contains(r#""drained":true"#)),
        "{}",
        status()
    );
    assert!(status().contains(r#""released":1"#), "{}", status());
    // docs/specs/ebs-open-items AC-2: its lease says so within about two
    // renewals (every 2 s here).
    assert!(
        until(30, || lease_drain(&root, id)
            == Some(oss_format::DrainPhase::Drained)),
        "{:?}",
        lease_drain(&root, id)
    );

    assert!(!pins(&copies[holder]), "the drained holder let its pins go");
    assert!(
        pins(&copies[1 - holder]),
        "the other node keeps the shard now"
    );
    assert!(
        recorded(&root, id).is_empty(),
        "and its record names nothing"
    );
    let ready = support::request(again.addr(), "GET", "/_serverless/ready", None);
    assert_eq!(ready.status, 503, "{}", ready.text());
}
