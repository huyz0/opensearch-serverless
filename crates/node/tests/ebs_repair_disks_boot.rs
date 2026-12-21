//! docs/specs/ebs-accept EA-v-b (AC-7, repair after a node loss): with the
//! switch on and `serverless.copies.repair` left off, a lost holder's line
//! of an `ebs` shard is copied to a live node from the shard's other
//! holders, with every segment blob gone from the object store, before its
//! record is cleared. No writer's copy counts in a repair (EA-v design V1),
//! but the repairing node is asked as a holder (EA-v-e), so three nodes in
//! three zones still repair after a loss.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/seed.rs"]
mod seed;

#[path = "support/mod.rs"]
mod support;

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::state::BlobState;
use oss_blob::{BlobStore, FsStore};
use oss_cluster::holdings::Holdings;
use oss_cluster::holdings::pending::PendingRepairs;
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

const EBS: &str =
    r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;

/// Node `id` in `zone` of a fleet whose holders confirm copies.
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
                (
                    "cluster.routing.allocation.unassigned.node_left.delayed_timeout",
                    Some("1s"),
                ),
                ("serverless.lease.ttl_millis", Some("3000")),
                ("serverless.copies.holder.enabled", Some("true")),
                ("serverless.copies.confirm_timeout_millis", Some("2000")),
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
        "OSS_DRAIN_SETTLE_MS" => Some("500".to_owned()),
        _ => None,
    };
    let config = seed::node_config(lookup);
    start(&config).expect("starts")
}

/// Whether `check` holds within `secs` seconds, asked every 200 ms.
fn until(secs: u64, mut check: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    loop {
        if check() {
            return true;
        }
        if Instant::now() > deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

fn stats(node: &Node) -> String {
    support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_copies",
        None,
    )
    .text()
}

/// The number after the first `"key":` in `text`.
fn count(text: &str, key: &str) -> Option<u64> {
    let at = text.find(&format!("\"{key}\":"))? + key.len() + 3;
    text[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

fn state(root: &Path) -> BlobState {
    BlobState::new(Arc::new(FsStore::new(root).unwrap()))
}

/// The shards node `node`'s holdings record names.
fn recorded(root: &Path, node: &str) -> Vec<String> {
    let mut found = Vec::new();
    Holdings::read(&state(root), "", node, &mut |s| found.push(s.to_owned())).unwrap();
    found
}

/// The nodes the pending repairs register names.
fn pending(root: &Path) -> Vec<String> {
    let (_, entries) = PendingRepairs::new(&state(root), "")
        .unwrap()
        .read()
        .unwrap();
    entries.into_iter().map(|e| e.node_id).collect()
}

/// Removes every segment blob of index `index` from the store at `root`.
fn drop_segment_blobs(root: &Path, index: &str) -> usize {
    let mut dropped = 0;
    for shard in std::fs::read_dir(root.join("segments")).unwrap().flatten() {
        let name = shard.file_name().to_string_lossy().into_owned();
        if !name.starts_with(&format!("{index}#")) {
            continue;
        }
        for entry in std::fs::read_dir(shard.path()).unwrap().flatten() {
            // Term directories hold the blobs; the commit register is a file.
            if entry.file_type().unwrap().is_dir() {
                dropped += std::fs::read_dir(entry.path()).unwrap().count();
                std::fs::remove_dir_all(entry.path()).unwrap();
            }
        }
    }
    dropped
}

// docs/specs/ebs-accept AC-7 (EA-v-b)
#[test]
fn a_lost_holders_ebs_line_is_copied_from_holders_with_the_repair_off() {
    lose_a_holder(4);
}

// docs/specs/ebs-accept AC-7 (EA-v-e)
#[test]
fn three_nodes_in_three_zones_repair_after_one_is_lost() {
    lose_a_holder(3);
}

/// A fleet holding an `ebs` index `kept` whose segment blobs are gone from
/// the object store.
struct Fleet {
    dir: TempDir,
    root: std::path::PathBuf,
    nodes: Vec<Option<Node>>,
    uuid: String,
    /// The shard's writer and a node holding it besides.
    writer: usize,
    holder: usize,
}

/// `fleet` nodes over three zones, the switch on, one document written to
/// a one-shard `ebs` index and published to a holder besides its writer,
/// then every segment blob of it deleted from the object store.
fn ebs_fleet(fleet: usize) -> Fleet {
    let dir = TempDir::new("ebs-repair-disks");
    let root = dir.path().join("store");
    std::fs::create_dir_all(&root).unwrap();
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let nodes: Vec<Option<Node>> = (1..=fleet)
        .map(|i| {
            Some(zoned(
                &store,
                dir.path(),
                &format!("n{i}"),
                &format!("az{}", (i - 1) % 3 + 1),
            ))
        })
        .collect();
    let first = nodes[0].as_ref().expect("running");
    let on = r#"{"persistent":{"serverless.storage.ebs.enabled":true}}"#;
    let set = support::request(
        first.addr(),
        "PUT",
        "/_cluster/settings",
        Some(on.as_bytes()),
    );
    assert_eq!(set.status, 200, "{}", set.text());
    assert!(
        until(30, || support::request(
            first.addr(),
            "PUT",
            "/kept",
            Some(EBS.as_bytes())
        )
        .status
            == 200),
        "created"
    );
    let doc = br#"{"n":1}"#;
    assert!(
        until(60, || {
            let put = support::request(first.addr(), "PUT", "/kept/_doc/1", Some(doc));
            (200..300).contains(&put.status)
        }),
        "never written"
    );
    let got = support::request(first.addr(), "GET", "/kept/_settings", None).text();
    let at = got.find(r#""uuid":""#).expect("uuid") + 8;
    let uuid = got[at..].split('"').next().expect("closed").to_owned();
    // The writer kept its own copy and another node holds the commit.
    let (mut writer, mut holder) = (None, None);
    assert!(
        until(60, || {
            let _ = support::request(first.addr(), "POST", "/kept/_refresh", None);
            let all: Vec<String> = nodes.iter().flatten().map(stats).collect();
            writer = all
                .iter()
                .position(|s| count(s, "own_kept").is_some_and(|n| n > 0));
            holder = (0..fleet).find(|&i| {
                Some(i) != writer
                    && recorded(&root, &format!("n{}", i + 1))
                        .iter()
                        .any(|l| l.starts_with(&uuid))
            });
            writer.is_some() && holder.is_some()
        }),
        "no writer kept and no other node holds: {:?}",
        nodes.iter().flatten().map(stats).collect::<Vec<_>>()
    );
    let (writer, holder) = (writer.expect("a writer"), holder.expect("a holder"));
    assert!(
        drop_segment_blobs(&root, "kept") > 0,
        "segment blobs in the bucket"
    );
    Fleet {
        dir,
        root,
        nodes,
        uuid,
        writer,
        holder,
    }
}

/// `fleet` nodes over three zones; a non-writer holder of an `ebs` shard
/// is killed and its line is copied up before its record is cleared.
fn lose_a_holder(fleet: usize) {
    let Fleet {
        dir: _dir,
        root,
        mut nodes,
        uuid,
        writer,
        holder,
    } = ebs_fleet(fleet);
    let lost = format!("n{}", holder + 1);
    nodes[holder].take().expect("running").crash();
    let live: Vec<&Node> = nodes.iter().flatten().collect();
    let all_stats = || live.iter().map(|n| stats(n)).collect::<Vec<_>>().join("\n");
    assert!(
        until(120, || recorded(&root, &lost).is_empty()
            && pending(&root).is_empty()),
        "cleared: record {:?}, pending {:?}, stats {}",
        recorded(&root, &lost),
        pending(&root),
        all_stats()
    );
    let others = (0..fleet).filter(|&i| i != writer && i != holder);
    assert!(
        others
            .map(|i| format!("n{}", i + 1))
            .any(|name| recorded(&root, &name).iter().any(|l| l.starts_with(&uuid))),
        "another live node holds the shard now: {}",
        all_stats()
    );
    let text = all_stats();
    assert!(text.contains(r#""walk":{"walks":"#), "{text}");
    assert!(
        text.split('\n')
            .any(|s| count(s, "copied").is_some_and(|n| n > 0) && s.contains(r#""ebs_waiting":0"#)),
        "{text}"
    );
}

// docs/specs/ebs-accept AC-8 (EA-vi-a3)
#[test]
fn a_holder_restarted_without_its_copies_has_its_ebs_shard_copied_up_again() {
    let Fleet {
        dir,
        root,
        mut nodes,
        uuid,
        holder,
        ..
    } = ebs_fleet(3);
    let name = format!("n{}", holder + 1);
    nodes[holder].take().expect("running").crash();
    // Its pin log and extents are gone, as on a replaced disk; restarted
    // before its lease runs out, so only its own start drops the line.
    let copies = dir.path().join(format!("copies-{name}"));
    for sub in ["pins.v2", "extents.v2"] {
        std::fs::remove_dir_all(copies.join(sub)).unwrap();
    }
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let zone = format!("az{}", holder % 3 + 1);
    let node = zoned(&store, dir.path(), &name, &zone);
    let relost = || {
        let text = stats(&node);
        text.find(r#""relost":{"#)
            .map_or_else(String::new, |at| text[at..].to_owned())
    };
    assert!(
        until(90, || count(&relost(), "kept").is_some_and(|n| n >= 1)),
        "copied up again: {}",
        relost()
    );
    assert!(
        recorded(&root, &name).iter().any(|l| l.starts_with(&uuid)),
        "the restarted node holds the shard again: {}",
        relost()
    );
    assert!(
        until(10, || !copies.join("relost.v2").exists()),
        "the line leaves the node's relost file once kept"
    );
}

// docs/specs/ebs-accept AC-7 (EA-v-c)
#[test]
fn a_damaged_copy_of_an_ebs_shard_is_scrubbed_good_again_from_its_holders() {
    let Fleet {
        dir, nodes, holder, ..
    } = ebs_fleet(3);
    let node = nodes[holder].as_ref().expect("running");
    let rate = br#"{"persistent":{"serverless.copies.scrub.bytes_per_second":1048576}}"#;
    let set = support::request(node.addr(), "PUT", "/_cluster/settings", Some(rate));
    assert_eq!(set.status, 200, "{}", set.text());
    let extents = dir.path().join(format!("copies-n{}", holder + 1));
    assert!(damage(&extents) >= 1, "extent files damaged");
    let scrub = || {
        let text = stats(node);
        // Empty until the scrub has started; every count below is then None.
        text.find(r#""scrub":{"#)
            .map_or_else(String::new, |at| text[at..].to_owned())
    };
    assert!(
        until(60, || count(&scrub(), "from_peers").is_some_and(|n| n >= 1)),
        "copied again from holders: {}",
        scrub()
    );
    let after = scrub();
    assert!(count(&after, "corrupt").is_some_and(|n| n >= 1), "{after}");
    assert!(count(&after, "repaired").is_some_and(|n| n >= 1), "{after}");
    assert_eq!(count(&after, "unserved"), Some(0), "{after}");
}

// docs/specs/ebs-accept AC-7 (EA-v-d)
#[test]
fn a_draining_writer_hands_its_ebs_shard_on_then_drains() {
    let Fleet {
        dir,
        root,
        nodes,
        uuid,
        writer,
        ..
    } = ebs_fleet(3);
    let at = nodes[writer].as_ref().expect("running");
    let asked = support::request(at.addr(), "POST", "/_serverless/drain", None);
    assert_eq!(asked.status, 200, "{}", asked.text());
    let status = || support::request(at.addr(), "GET", "/_serverless/drain", None).text();
    assert!(
        until(120, || status().contains(r#""drained":true"#)),
        "drained: {} {}",
        status(),
        stats(at)
    );
    let name = format!("n{}", writer + 1);
    assert!(
        !recorded(&root, &name).iter().any(|l| l.starts_with(&uuid)),
        "the drained writer holds nothing of the shard"
    );
    // A drained node takes no new quorum log epochs (ebs-drain-quorum):
    // with one node a zone, writes resume once a node replaces it.
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(&root).unwrap());
    let _replacement = zoned(
        &store,
        dir.path(),
        &format!("n{}", nodes.len() + 1),
        &format!("az{}", writer % 3 + 1),
    );
    // Another node writes and serves the shard, its segment blobs still
    // gone from the object store: kept from holders, never the bucket.
    let other = nodes
        .iter()
        .enumerate()
        .find(|(i, _)| *i != writer)
        .and_then(|(_, n)| n.as_ref())
        .expect("another node");
    let doc = br#"{"n":2}"#;
    assert!(
        until(60, || {
            let put = support::request(other.addr(), "PUT", "/kept/_doc/2", Some(doc));
            (200..300).contains(&put.status)
        }),
        "written after the drain"
    );
    for id in ["1", "2"] {
        let got = support::request(other.addr(), "GET", &format!("/kept/_doc/{id}"), None);
        assert!(
            got.text().contains(r#""found":true"#),
            "{id}: {}",
            got.text()
        );
    }
    // The successor kept the commit from holders before opening it, then
    // kept its own copy of its first commit.
    let successor = |n: &Node| {
        let s = stats(n);
        let kept = |k: &str| count(&s, k).is_some_and(|n| n > 0);
        (kept("taken_kept") || kept("standby_kept")) && kept("own_kept")
    };
    assert!(
        until(60, || {
            let _ = support::request(other.addr(), "POST", "/kept/_refresh", None);
            nodes
                .iter()
                .enumerate()
                .any(|(i, n)| i != writer && n.as_ref().is_some_and(successor))
        }),
        "a successor: {}",
        nodes
            .iter()
            .flatten()
            .map(stats)
            .collect::<Vec<_>>()
            .join(" | ")
    );
}

/// Flips the middle byte, in place, of every extent file under `dir`; pin
/// logs and every other file are left alone.
fn damage(dir: &Path) -> usize {
    use std::io::{Read, Seek, SeekFrom, Write};
    let mut damaged = 0;
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if !path.ends_with("pins.v2") {
                damaged += damage(&path);
            }
            continue;
        }
        if !path.to_string_lossy().contains("extents") {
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
