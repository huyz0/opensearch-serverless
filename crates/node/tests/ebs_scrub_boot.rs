//! docs/specs/ebs-scrub AC-5, AC-12 and AC-13: a booted holder whose pinned copy
//! is damaged on disk finds it corrupt at its next scrub cycle, holds a
//! good copy again, and shows the scrub in node stats; the rate is turned
//! on through the persisted setting while the node runs.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
// ARITH: test counts and offsets are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/mod.rs"]
mod support;

use std::net::SocketAddr;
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
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let config = seed::node_config(lookup);
    start(&config).expect("starts")
}

fn seed(root: &Path) {
    let store: Arc<dyn oss_blob::BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(
            &[
                ("serverless.copies.holder.enabled", Some("true")),
                (
                    "cluster.routing.allocation.disk.threshold_enabled",
                    Some("false"),
                ),
                ("serverless.copies.publish_gate", Some("enforce")),
                ("serverless.copies.min", Some("2")),
                ("serverless.copies.min_zones", Some("1")),
                ("serverless.copies.confirm_timeout_millis", Some("2000")),
                ("serverless.copies.scrub.bytes_per_second", Some("0")),
            ],
            &mut buf,
        )
        .unwrap();
}

fn pins(copies: &Path) -> bool {
    std::fs::read_dir(copies.join("pins.v2")).is_ok_and(|dir| {
        dir.flatten()
            .any(|e| e.metadata().is_ok_and(|m| m.is_file() && m.len() > 0))
    })
}

/// Flips the middle byte of every local extent file under `dir`, in place.
fn damage(dir: &Path) -> usize {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut damaged = 0;
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            damaged += damage(&path);
            continue;
        }
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .unwrap();
        let middle = file.metadata().unwrap().len() / 2;
        if middle == 0 {
            continue;
        }
        let mut byte = [0u8];
        file.seek(SeekFrom::Start(middle)).unwrap();
        file.read_exact(&mut byte).unwrap();
        byte[0] ^= 0x40;
        file.seek(SeekFrom::Start(middle)).unwrap();
        file.write_all(&byte).unwrap();
        damaged += 1;
    }
    damaged
}

/// The node's `serverless_copies` stats.
fn stats(addr: SocketAddr) -> String {
    support::request(addr, "GET", "/_nodes/_local/stats/serverless_copies", None).text()
}

/// The scrub's counter `name` in the node's stats; 0 while they are not
/// shown.
fn scrubbed(addr: SocketAddr, name: &str) -> u64 {
    let stats = stats(addr);
    let Some(at) = stats.find(r#""scrub":{"#) else {
        return 0;
    };
    let scrub = &stats[at..];
    let at = scrub.find(&format!("\"{name}\":")).expect(name) + name.len() + 3;
    scrub[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap()
}

/// Waits for two more cycles that read `files` more files.
fn cycles_after(at: SocketAddr) -> bool {
    let (cycles, files) = (scrubbed(at, "cycles"), scrubbed(at, "files"));
    until(20, || {
        scrubbed(at, "cycles") >= cycles + 2 && scrubbed(at, "files") > files
    })
}

fn until(secs: u64, mut what: impl FnMut() -> bool) -> bool {
    let end = Instant::now()
        .checked_add(Duration::from_secs(secs))
        .unwrap();
    while Instant::now() <= end {
        if what() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    false
}

// docs/specs/ebs-scrub AC-5, AC-12 and AC-13
#[test]
fn a_damaged_pinned_copy_is_found_corrupt_and_held_good_again() {
    let dir = TempDir::new("ebs-scrub-boot");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    seed(&root);
    let copies: Vec<_> = (1..=2)
        .map(|n| dir.path().join(format!("copies-{n}")))
        .collect();
    let nodes = [node("n1", &root, &copies[0]), node("n2", &root, &copies[1])];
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
    assert!(until(30, || {
        support::request(addr, "POST", "/logs/_refresh", None).text() == ok
    }));
    let holder = usize::from(pins(&copies[1]));
    assert!(pins(&copies[holder]));
    let at = nodes[holder].addr();
    // Off by default: nothing read, and no scrub stats shown.
    std::thread::sleep(Duration::from_secs(3));
    assert!(!stats(at).contains(r#""scrub":"#), "{}", stats(at));
    // Turned on while the nodes run.
    let on = support::request(
        addr,
        "PUT",
        "/_cluster/settings",
        Some(br#"{"persistent":{"serverless.copies.scrub.bytes_per_second":1048576}}"#),
    );
    assert_eq!(on.status, 200, "{}", on.text());
    assert!(until(20, || scrubbed(at, "files") >= 1), "{}", stats(at));
    assert_eq!(scrubbed(at, "corrupt"), 0);
    assert!(damage(&copies[holder].join("extents.v2")) >= 1);
    assert!(until(30, || scrubbed(at, "repaired") >= 1), "{}", stats(at));
    assert!(scrubbed(at, "corrupt") >= 1);
    // A full cycle after the repair takes in every damaged run; the
    // cycles after it read the copies held now and find nothing bad.
    assert!(cycles_after(at), "{}", stats(at));
    let corrupt = scrubbed(at, "corrupt");
    assert!(cycles_after(at), "{}", stats(at));
    assert_eq!(
        scrubbed(at, "corrupt"),
        corrupt,
        "nothing bad after the repair"
    );
    assert_eq!(scrubbed(at, "unrepaired_now"), 0);
    assert!(pins(&copies[holder]), "the shard is still held");
}
