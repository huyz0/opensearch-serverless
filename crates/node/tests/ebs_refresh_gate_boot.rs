//! docs/specs/ebs-refresh-gate AC-1 to AC-4: what a writer whose publishes
//! a stopped holder holds back does under `enforce` and the default
//! visibility (`everywhere`): readers see acked writes from the tail, the
//! keep reports what it holds and drops, and once the holder is back the
//! next publish applies and nothing acked is lost.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
// ARITH: a booted test's sizes and counts are small; an overflow panics it.
#![allow(clippy::arithmetic_side_effects)]

#[path = "support/mod.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobStore, FsStore};
use oss_node::boot::{Node, start};
use oss_testkit::TempDir;

/// The records a shard's keep holds at most before it drops the oldest.
const SHARD_RECORDS: u64 = 20_000;
/// The bytes a shard's keep holds at most before it drops the oldest.
const SHARD_BYTES: u64 = 16 << 20;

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
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "100",
                _ => return None,
            }
            .to_owned(),
        )
    };
    let (config, _) = oss_node::boot::persisted::node_config(lookup).expect("valid");
    start(&config).expect("starts")
}

/// Three copies in one zone, enforced, with a short confirm timeout: the
/// writer and both other nodes must keep a commit before it publishes.
fn seed(root: &Path) {
    let store: Arc<dyn BlobStore> = Arc::new(FsStore::new(root).unwrap());
    let mut buf = vec![0u8; oss_format::MAX_CLUSTER_SETTINGS_BYTES];
    let pairs = [
        (
            "cluster.routing.allocation.disk.threshold_enabled",
            Some("false"),
        ),
        ("serverless.copies.holder.enabled", Some("true")),
        ("serverless.copies.publish_gate", Some("enforce")),
        ("serverless.copies.min", Some("3")),
        ("serverless.copies.min_zones", Some("1")),
        ("serverless.copies.confirm_timeout_millis", Some("500")),
        // Staged commits reach the register after 2 s, not 60: the gate is
        // asked at each checkpoint.
        (
            "serverless.wal.node_log.commits.checkpoint_millis",
            Some("2000"),
        ),
    ];
    oss_meta::ClusterConfig::new(store, "")
        .unwrap()
        .update(&pairs, &mut buf)
        .unwrap();
}

/// Asks `what` until it answers true, for at most `secs` seconds.
fn until(secs: u64, mut what: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(secs);
    loop {
        if what() {
            return true;
        }
        if Instant::now() > end {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The number after `"<field>":` following `after` in `text`, if any.
fn number_in(text: &str, after: &str, field: &str) -> Option<u64> {
    let rest = &text[text.find(after)?..];
    let key = format!("\"{field}\":");
    let f = rest.find(&key)?;
    rest[f + key.len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// [`number_in`], failing the test when the field is missing.
fn number(text: &str, after: &str, field: &str) -> u64 {
    number_in(text, after, field).unwrap_or_else(|| panic!("no {field} after {after}: {text}"))
}

fn stats(node: &Node, section: &str) -> String {
    support::request(
        node.addr(),
        "GET",
        &format!("/_nodes/_local/stats/{section}"),
        None,
    )
    .text()
}

/// `n` documents of `size` bytes of text, as a bulk body, ids from `first`.
fn bulk_body(first: u64, n: u64, size: usize) -> String {
    let text = "x".repeat(size);
    let mut body = String::new();
    for id in first..first + n {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"held\",\"_id\":\"{id}\"}}}}\n{{\"text\":\"{text}\"}}\n"
        ));
    }
    body
}

fn bulk(node: &Node, first: u64, n: u64, size: usize) {
    let body = bulk_body(first, n, size);
    let reply = support::request(node.addr(), "POST", "/_bulk", Some(body.as_bytes()));
    assert!(
        reply.status == 200 && reply.text().contains("\"errors\":false"),
        "{}",
        reply.text()
    );
}

/// The count `node` answers, with no refresh.
fn count(node: &Node) -> Option<u64> {
    let reply = support::request(node.addr(), "GET", "/held/_count", None);
    (reply.status == 200).then(|| number_in(&reply.text(), "{", "count"))?
}

/// The commit shard 0 of `held` last published, as bytes.
fn manifest(root: &Path, uuid: &str) -> Option<Vec<u8>> {
    let store = FsStore::new(root).unwrap();
    let at = oss_format::ShardRef {
        index: "held",
        uuid,
        shard: 0,
    };
    let key = at.manifest_key("").unwrap();
    let mut buf = vec![0u8; 1 << 16];
    let read = store.read_register(&key, &mut buf).unwrap()?;
    buf.truncate(read.len);
    Some(buf)
}

/// The files under `dir`, at any depth, each with when it was last
/// written: a blob written again at the same key shows as changed.
fn files_under(dir: &Path) -> Vec<(PathBuf, std::time::SystemTime)> {
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            match entry.metadata() {
                Ok(m) if m.is_dir() => stack.push(entry.path()),
                Ok(m) => files.push((entry.path(), m.modified().expect("mtime"))),
                Err(_) => {}
            }
        }
    }
    files.sort();
    files
}

/// Three nodes holding `held` (one shard, published by age each second),
/// its first write published: the nodes, the writer's place, a holder's
/// place that is not the writer, the index uuid.
struct Fleet {
    dir: TempDir,
    root: PathBuf,
    nodes: Vec<Option<Node>>,
    writer: usize,
    stopped: usize,
    reader: usize,
    uuid: String,
}

impl Fleet {
    fn new(name: &str) -> Self {
        let dir = TempDir::new(name);
        let root = dir.path().join("store");
        std::fs::create_dir_all(&root).unwrap();
        seed(&root);
        let mut fleet = Self {
            nodes: Vec::new(),
            root,
            dir,
            writer: 0,
            stopped: 0,
            reader: 0,
            uuid: String::new(),
        };
        for i in 0..3 {
            let n = fleet.start(i);
            fleet.nodes.push(Some(n));
        }
        let first = fleet.node(0);
        let create = br#"{"settings":{"number_of_shards":1,"refresh_interval":"1s"}}"#;
        let created = support::request(first.addr(), "PUT", "/held", Some(create));
        assert_eq!(created.status, 200, "{}", created.text());
        let body = bulk_body(0, 1, 16);
        assert!(
            until(60, || {
                support::request(
                    fleet.node(0).addr(),
                    "POST",
                    "/_bulk",
                    Some(body.as_bytes()),
                )
                .text()
                .contains("\"errors\":false")
            }),
            "the first write never acked: three holders take the shard"
        );
        let got = support::request(fleet.node(0).addr(), "GET", "/held/_settings", None).text();
        let at = got.find(r#""uuid":""#).expect("uuid") + 8;
        fleet.uuid = got[at..].split('"').next().expect("closed").to_owned();
        assert!(
            until(30, || manifest(&fleet.root, &fleet.uuid).is_some()),
            "the first write is published with three copies"
        );
        fleet.writer = (0..3)
            .find(|i| {
                number_in(&stats(fleet.node(*i), "serverless_copies"), "{", "enough")
                    .is_some_and(|n| n > 0)
            })
            .expect("the writer confirmed a commit");
        fleet.stopped = (fleet.writer + 1) % 3;
        fleet.reader = (fleet.writer + 2) % 3;
        fleet
    }

    fn start(&self, i: usize) -> Node {
        let copies = self.dir.path().join(format!("copies-{i}"));
        node(&format!("n{i}"), &self.root, &copies)
    }

    fn node(&self, i: usize) -> &Node {
        self.nodes[i].as_ref().expect("running")
    }

    fn writer(&self) -> &Node {
        self.node(self.writer)
    }

    fn reader(&self) -> &Node {
        self.node(self.reader)
    }

    fn tail(&self) -> String {
        stats(self.writer(), "serverless_tail")
    }

    fn kept(&self, field: &str) -> u64 {
        number(&self.tail(), "\"kept\":{", field)
    }

    fn manifest(&self) -> Option<Vec<u8>> {
        manifest(&self.root, &self.uuid)
    }

    /// Stops the holder that is not the writer nor the counting reader.
    fn stop_holder(&mut self) {
        self.nodes[self.stopped].take().expect("running").crash();
    }

    /// Starts the stopped holder again in place: same id, same copies.
    fn restart_holder(&mut self) {
        let n = self.start(self.stopped);
        self.nodes[self.stopped] = Some(n);
    }

    fn short(&self) -> u64 {
        number(&stats(self.writer(), "serverless_copies"), "{", "short")
    }
}

// docs/specs/ebs-refresh-gate AC-1, AC-2, AC-3
#[test]
fn below_the_cap_a_held_publish_leaves_writes_visible_and_the_next_publish_swaps_the_kept_commit() {
    let mut fleet = Fleet::new("ebs-refresh-gate-below");
    let tail = fleet.tail();
    assert!(
        tail.contains("\"kept\":{") && tail.contains("\"refreshes\":{"),
        "the writer reports its keep: {tail}"
    );
    let published = fleet.manifest();
    fleet.stop_holder();
    // 30 bulks of 10 every 100 ms: 300 records held, far below the keep's
    // 20,000 records and 16 MiB.
    const BULKS: u64 = 30;
    const EACH: u64 = 10;
    const { assert!(BULKS * EACH < SHARD_RECORDS) };
    let mut acked = 1u64;
    let mut slowest = Duration::ZERO;
    for _ in 0..BULKS {
        bulk(fleet.writer(), acked, EACH, 64);
        acked += EACH;
        let at = Instant::now();
        assert!(
            until(2, || count(fleet.reader()) == Some(acked)),
            "a non-owner node counts {acked} acked writes within 2 s, not {:?}: {}",
            count(fleet.reader()),
            fleet.tail()
        );
        slowest = slowest.max(at.elapsed());
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(
        fleet.manifest(),
        published,
        "no commit published while a holder was stopped (slowest count {slowest:?})"
    );
    let shorts = fleet.short();
    assert!(
        shorts > 0,
        "the publishes by age came up short: {}",
        stats(fleet.writer(), "serverless_copies")
    );
    let tail = fleet.tail();
    assert_eq!(fleet.kept("records"), acked - 1, "{tail}");
    assert!(fleet.kept("bytes") > 0, "{tail}");
    assert!(fleet.kept("high_records") >= acked - 1, "{tail}");
    assert_eq!(
        number(&tail, "\"serverless_tail\":{", "unheld_shards"),
        0,
        "{tail}"
    );
    assert_eq!(
        number(&tail, "\"serverless_tail\":{", "dropped"),
        0,
        "{tail}"
    );
    // A refresh is answered from the tail: it publishes nothing.
    let from_tail = number(&tail, "\"refreshes\":{", "from_tail");
    let fell_back = number(&tail, "\"refreshes\":{", "fell_back");
    let refreshed = support::request(fleet.writer().addr(), "POST", "/held/_refresh", None);
    assert_eq!(refreshed.status, 200, "{}", refreshed.text());
    let tail = fleet.tail();
    assert_eq!(
        number(&tail, "\"refreshes\":{", "from_tail"),
        from_tail + 1,
        "{tail}"
    );
    assert_eq!(
        number(&tail, "\"refreshes\":{", "fell_back"),
        fell_back,
        "the refresh fell back to no publish: {tail}"
    );
    // Two more short publishes after the last write: a commit holding every
    // write is staged, uploaded once.
    assert!(
        until(30, || fleet.short() >= shorts + 2),
        "the gate kept trying"
    );
    let root = fleet.root.clone();
    let blobs = || {
        let mut all = files_under(&root.join("segments"));
        all.extend(files_under(&root.join("packs")));
        all
    };
    let uploaded = blobs();
    assert!(!uploaded.is_empty(), "the shard's blobs are where looked");
    fleet.restart_holder();
    assert!(
        until(60, || fleet.manifest() != published
            && fleet.kept("records") == 0),
        "the next publish applies and the keep lets go: {}",
        fleet.tail()
    );
    let after = blobs();
    // Only the shard's register moved: no segment file or pack was written
    // again.
    let added: Vec<_> = after
        .iter()
        .filter(|f| {
            let path = f.0.display().to_string();
            !uploaded.contains(f)
                && !path.ends_with("manifest")
                && !path.contains(".opensearch-register-locks")
        })
        .collect();
    assert!(
        added.is_empty(),
        "the staged commit was swapped with no new blob: {added:?}"
    );
    assert_eq!(count(fleet.reader()), Some(acked));
}

// docs/specs/ebs-refresh-gate AC-1, AC-4
#[test]
fn past_the_cap_a_held_publish_drops_from_the_keep_refresh_is_short_and_nothing_acked_is_lost() {
    let mut fleet = Fleet::new("ebs-refresh-gate-past");
    fleet.stop_holder();
    // 5,000 documents of 4 KiB: about 20 MiB, past the keep's 16 MiB.
    const BULKS: u64 = 10;
    const EACH: u64 = 500;
    const SIZE: usize = 4096;
    const { assert!(BULKS * EACH * SIZE as u64 > SHARD_BYTES) };
    let mut acked = 1u64;
    for _ in 0..BULKS {
        bulk(fleet.writer(), acked, EACH, SIZE);
        acked += EACH;
    }
    let tail = fleet.tail();
    assert!(fleet.kept("bytes") <= SHARD_BYTES, "{tail}");
    assert!(fleet.kept("high_bytes") <= SHARD_BYTES, "{tail}");
    assert!(fleet.kept("records") < acked - 1, "{tail}");
    assert!(
        number(&tail, "\"serverless_tail\":{", "dropped") > 0,
        "{tail}"
    );
    assert_eq!(
        number(&tail, "\"serverless_tail\":{", "unheld_shards"),
        1,
        "{tail}"
    );
    // The keep cannot answer it: the refresh falls back to a publish, and
    // comes up short. The broadcast refresh names each failure's reason.
    let fell_back = number(&tail, "\"refreshes\":{", "fell_back");
    let refreshed = support::request(fleet.writer().addr(), "POST", "/_refresh", None).text();
    assert!(
        refreshed.contains(r#""failed":1"#)
            && refreshed.contains("too few holders confirmed the commit's files"),
        "{refreshed}"
    );
    let tail = fleet.tail();
    assert_eq!(
        number(&tail, "\"refreshes\":{", "fell_back"),
        fell_back + 1,
        "{tail}"
    );
    fleet.restart_holder();
    assert!(
        until(60, || count(fleet.reader()) == Some(acked)),
        "every acked write is served once a publish applies: {:?} of {acked}: {}",
        count(fleet.reader()),
        fleet.tail()
    );
    assert!(
        until(30, || number(
            &fleet.tail(),
            "\"serverless_tail\":{",
            "unheld_shards"
        ) == 0),
        "{}",
        fleet.tail()
    );
}
