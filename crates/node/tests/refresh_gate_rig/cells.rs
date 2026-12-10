//! One refresh-gate measurement cell: a fresh three-node fleet, the writes,
//! refreshes and probes, and what they measured.

// Shared by two measurement binaries, each printing only some of the
// figures.
#![allow(dead_code)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::S3Op;

use super::{Acks, cpu_seconds, number};
use crate::suite_rig::{Cluster, request, wait_for};

/// One cell's settings.
#[derive(Clone, Copy)]
pub struct Cell {
    /// The copy gate's mode.
    pub gate: &'static str,
    /// The refresh visibility.
    pub visibility: &'static str,
    /// Documents written a second.
    pub docs_per_sec: u64,
    /// The holders' copy pace (`indices.replication.max_bytes_per_sec`).
    pub pace: Option<&'static str>,
    /// The writer's tail pressure switch
    /// (`serverless.wal.node_log.commits.pressure_flush`).
    pub pressure: bool,
    /// Whether a client refreshes the index once a second.
    pub refreshes: bool,
    /// The index's `refresh_interval`: `-1` publishes only on a refresh.
    pub refresh_interval: &'static str,
    /// The bytes of text in each document.
    pub doc_bytes: usize,
}

/// The node's stats `section`, as text.
pub fn stats(cluster: &Cluster, slot: usize, section: &str) -> String {
    cluster
        .call(
            slot,
            "GET",
            &format!("/_nodes/_local/stats/{section}"),
            None,
        )
        .text()
}

/// What one cell measured.
pub struct Figures {
    /// Writes acknowledged a second.
    pub rate: f64,
    /// Each client refresh's time, sorted.
    pub refresh: Vec<Duration>,
    /// Client refreshes not answered as one successful shard.
    pub refresh_failed: u64,
    /// Refreshes the writer answered with a publish.
    pub fell_back: u64,
    /// The cell's seconds.
    pub elapsed: f64,
    /// Ack to visible on the non-owner node, sorted.
    pub visible: Vec<Duration>,
    /// The oldest kept record's age at each keep sample, sorted.
    pub keep_age: Vec<Duration>,
    /// The most records the keep held at a sample.
    pub kept_records: u64,
    /// The most bytes the keep held at a sample.
    pub kept_bytes: u64,
    /// Records the keep dropped.
    pub dropped: u64,
    /// Register writes of the shard, by its generation.
    pub commits: u64,
    /// Confirm time and commits the gate counted.
    pub gate_millis: Option<(u64, u64)>,
    /// Gate rounds that came up short.
    pub short: u64,
    /// Gate rounds refused as busy.
    pub busy: u64,
    /// GETs and ranged GETs the emulator served.
    pub gets: u64,
    /// PUTs the emulator served.
    pub puts: u64,
    /// This process's CPU seconds, divided by three.
    pub cpu: f64,
    /// Each acknowledged bulk's time from when it was due (not when it was
    /// sent, so a writer thread falling behind counts its wait), sorted.
    pub write: Vec<Duration>,
    /// Visibility samples during which the non-owner node answered a count
    /// with other than 200 at least once.
    pub refused: u64,
    /// Visibility samples that gave up after 30 s.
    pub visible_gave_up: u64,
    /// The writer's pressure flushes.
    pub pressure_flushes: u64,
    /// The writer's pressure full publishes.
    pub pressure_publishes: u64,
    /// Visibility samples still waiting when the cell ended.
    pub visible_cut: u64,
    /// Bulks not answered 200 with no item errors.
    pub write_failed: u64,
}

/// Writes `cell.docs_per_sec` documents a second into `index` through the
/// owner's node for `secs`, refreshing once a second when `cell.refreshes`,
/// while probes sample a non-owner node's count (one sample at a time) and
/// the owner's keep.
pub fn run(
    cluster: &Cluster,
    index: &str,
    owner: usize,
    reader: usize,
    cell: Cell,
    secs: u64,
) -> Figures {
    let uuid = {
        let got = cluster
            .call(owner, "GET", &format!("/{index}/_settings"), None)
            .text();
        let at = got.find(r#""uuid":""#).expect("uuid") + 8;
        got[at..].split('"').next().expect("closed").to_owned()
    };
    let manifest = oss_format::ShardRef {
        index,
        uuid: &uuid,
        shard: 0,
    }
    .manifest_key("")
    .expect("key");
    // At 10 a second one document a bulk, else ten.
    let each = if cell.docs_per_sec <= 10 { 1 } else { 10 };
    let bulks_per_sec = cell.docs_per_sec / each;
    // One bulk a second a thread: an ack waits out the log's window.
    let threads = bulks_per_sec.clamp(4, 100);
    let period = Duration::from_secs_f64(threads as f64 / bulks_per_sec as f64);
    let addr = cluster.node(owner).addr();
    let reader_addr = cluster.node(reader).addr();
    let tail_before = stats(cluster, owner, "serverless_tail");
    let copies_before = stats(cluster, owner, "serverless_copies");
    let (gets0, puts0) = (
        cluster.sent(S3Op::Get) + cluster.sent(S3Op::GetRange),
        cluster.sent(S3Op::Put),
    );
    // A register's first write takes a generation at random and each swap
    // adds one: a cell whose first commit lands mid-cell counts from the
    // first generation the keep probe sees (a swap before it is missed).
    let commits0 = cluster.register_generation(&manifest);
    let gave_up = AtomicU64::new(0);
    let first_seen = Mutex::new(None);
    let cpu0 = cpu_seconds();
    let acks = Arc::new(Acks::default());
    let writes = Mutex::new(Vec::new());
    let (refused, write_failed, cut) = (AtomicU64::new(0), AtomicU64::new(0), AtomicU64::new(0));
    let next_id = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let end = started + Duration::from_secs(secs);
    let figures = std::thread::scope(|s| {
        for t in 0..threads {
            let (acks, next_id, writes, write_failed) = (
                Arc::clone(&acks),
                Arc::clone(&next_id),
                &writes,
                &write_failed,
            );
            s.spawn(move || {
                let mut due = started + period.mul_f64(t as f64 / threads as f64);
                while Instant::now() < end {
                    if let Some(wait) = due.checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait);
                    }
                    let was_due = due;
                    due += period;
                    let first = next_id.fetch_add(each, Ordering::SeqCst);
                    let mut body = String::new();
                    for id in first..first + each {
                        body.push_str(&format!(
                            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id},\"text\":\"{}\"}}\n",
                            "x".repeat(cell.doc_bytes)
                        ));
                    }
                    let reply = request(addr, "POST", "/_bulk", Some(body.as_bytes()));
                    if reply.status == 200 && reply.text().contains("\"errors\":false") {
                        writes.lock().unwrap().push(was_due.elapsed());
                        acks.acked(each);
                    } else {
                        write_failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            });
        }
        // One refresh a second, through the owner.
        let refreshes = s.spawn(|| {
            let (mut took, mut failed) = (Vec::new(), 0u64);
            let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
            while cell.refreshes && Instant::now() < end {
                let at = Instant::now();
                let reply = request(addr, "POST", &format!("/{index}/_refresh"), None);
                took.push(at.elapsed());
                if reply.text() != ok {
                    failed += 1;
                }
                if let Some(wait) = Duration::from_secs(1).checked_sub(at.elapsed()) {
                    std::thread::sleep(wait);
                }
            }
            (took, failed)
        });
        // Ack to visible on the non-owner node, sampled every 250 ms.
        let visible = s.spawn(|| {
            let mut took = Vec::new();
            while Instant::now() < end {
                std::thread::sleep(Duration::from_millis(250));
                let Some((n, at)) = acks.latest() else {
                    continue;
                };
                let give_up = Instant::now() + Duration::from_secs(30);
                let (mut seen, mut was_refused) = (false, false);
                while Instant::now() < give_up && !stop.load(Ordering::Relaxed) {
                    let reply = request(reader_addr, "GET", &format!("/{index}/_count"), None);
                    was_refused |= reply.status != 200;
                    if number(&reply.text(), "{", "count").is_some_and(|c| c >= n) {
                        took.push(at.elapsed());
                        seen = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                if was_refused {
                    refused.fetch_add(1, Ordering::Relaxed);
                }
                if !seen {
                    let ended = if Instant::now() >= give_up {
                        &gave_up
                    } else {
                        &cut
                    };
                    ended.fetch_add(1, Ordering::Relaxed);
                }
            }
            took
        });
        // The keep: the oldest unpublished acked record's age, and the
        // most it held, every 500 ms.
        let keep = s.spawn(|| {
            let (mut ages, mut most_records, mut most_bytes) = (Vec::new(), 0, 0);
            while Instant::now() < end {
                std::thread::sleep(Duration::from_millis(500));
                let mut first = first_seen.lock().unwrap();
                if first.is_none() {
                    *first = cluster.register_generation(&manifest);
                }
                drop(first);
                let tail = stats(cluster, owner, "serverless_tail");
                let records = number(&tail, "\"kept\":{", "records").unwrap_or(0);
                most_records = most_records.max(records);
                most_bytes = most_bytes.max(number(&tail, "\"kept\":{", "bytes").unwrap_or(0));
                let total = acks.total.load(Ordering::SeqCst);
                if records > 0
                    && let Some(at) = acks.when(total.saturating_sub(records) + 1)
                {
                    ages.push(at.elapsed());
                }
            }
            (ages, most_records, most_bytes)
        });
        let (refresh, refresh_failed) = refreshes.join().unwrap();
        let (keep_age, kept_records, kept_bytes) = keep.join().unwrap();
        stop.store(true, Ordering::Relaxed);
        let visible = visible.join().unwrap();
        (
            refresh,
            refresh_failed,
            visible,
            keep_age,
            kept_records,
            kept_bytes,
        )
    });
    let (mut refresh, refresh_failed, mut visible, mut keep_age, kept_records, kept_bytes) =
        figures;
    refresh.sort();
    visible.sort();
    keep_age.sort();
    let elapsed = started.elapsed().as_secs_f64();
    let tail = stats(cluster, owner, "serverless_tail");
    let copies = stats(cluster, owner, "serverless_copies");
    let delta = |after: &str, before: &str, at: &str, field: &str| {
        number(after, at, field)
            .unwrap_or(0)
            .saturating_sub(number(before, at, field).unwrap_or(0))
    };
    let gate_commits = delta(
        &copies,
        &copies_before,
        "\"serverless_copies\":{",
        "commits",
    );
    Figures {
        rate: acks.total.load(Ordering::SeqCst) as f64 / elapsed,
        refresh,
        refresh_failed,
        elapsed,
        fell_back: delta(&tail, &tail_before, "\"refreshes\":{", "fell_back"),
        visible,
        keep_age,
        kept_records,
        kept_bytes,
        dropped: delta(&tail, &tail_before, "\"serverless_tail\":{", "dropped"),
        commits: match (commits0, *first_seen.lock().unwrap()) {
            (Some(before), _) => cluster.register_generation(&manifest).unwrap_or(before) - before,
            (None, Some(first)) => {
                cluster.register_generation(&manifest).unwrap_or(first) - first + 1
            }
            (None, None) => 0,
        },
        gate_millis: (gate_commits > 0).then(|| {
            (
                delta(
                    &copies,
                    &copies_before,
                    "\"serverless_copies\":{",
                    "confirm_time_in_millis",
                ),
                gate_commits,
            )
        }),
        short: delta(&copies, &copies_before, "\"serverless_copies\":{", "short"),
        busy: delta(&copies, &copies_before, "\"serverless_copies\":{", "busy"),
        gets: cluster.sent(S3Op::Get) + cluster.sent(S3Op::GetRange) - gets0,
        puts: cluster.sent(S3Op::Put) - puts0,
        cpu: (cpu_seconds() - cpu0) / 3.0,
        write: {
            let mut w = writes.into_inner().unwrap();
            w.sort();
            w
        },
        refused: refused.load(Ordering::Relaxed),
        visible_gave_up: gave_up.load(Ordering::Relaxed),
        visible_cut: cut.load(Ordering::Relaxed),
        write_failed: write_failed.load(Ordering::Relaxed),
        pressure_flushes: delta(
            &tail,
            &tail_before,
            "\"serverless_tail\":{",
            "pressure_flushes",
        ),
        pressure_publishes: delta(
            &tail,
            &tail_before,
            "\"serverless_tail\":{",
            "pressure_publishes",
        ),
    }
}

/// Three nodes in two zones over a fresh emulator, `cell`'s modes in the
/// register they start from, two copies in two zones.
pub fn fleet(dir: &std::path::Path, cell: Cell) -> Cluster {
    let mut cluster = Cluster::new(10_000, 1, false).expect("the emulator");
    let mut pairs = vec![
        ("cluster.routing.allocation.disk.threshold_enabled", "false"),
        ("cluster.routing.allocation.awareness.attributes", "zone"),
        ("serverless.copies.holder.enabled", "true"),
        ("serverless.copies.min", "2"),
        ("serverless.copies.min_zones", "2"),
        ("serverless.copies.publish_gate", cell.gate),
        ("serverless.search.refresh_visibility", cell.visibility),
    ];
    if cell.pressure {
        pairs.push(("serverless.wal.node_log.commits.pressure_flush", "true"));
    }
    if let Some(pace) = cell.pace {
        pairs.push(("indices.replication.max_bytes_per_sec", pace));
    }
    for (key, value) in pairs {
        cluster.put_setting(key, value);
    }
    for (id, zone) in [("n1", "az1"), ("n2", "az2"), ("n3", "az1")] {
        let copies = dir.join(id);
        cluster.set("OSS_LOCAL_COPY_DIR", &copies.display().to_string());
        cluster.set("OSS_LOCAL_COPY_BYTES", "4294967296");
        cluster.set("OSS_LOCAL_COPY_MAX_EXTENTS", "100000");
        cluster.set("OSS_NODE_ATTR_ZONE", zone);
        cluster.add(id);
    }
    wait_for("every node sees three", 60, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    cluster
}

/// Cell `i` on a fresh fleet: the index made, its shard taken and published
/// once (under enforce, a commit past the gate), then [`run`] for `secs`.
pub fn measure(i: usize, name: &str, cell: Cell, secs: u64) -> Figures {
    // A fresh fleet a cell: the keep, its high marks and the CPU are
    // the cell's own.
    let dir = oss_testkit::TempDir::new(&format!("{name}-{i}"));
    let cluster = fleet(dir.path(), cell);
    let index = format!("cell{i}");
    let create = format!(
        r#"{{"settings":{{"number_of_shards":1,"refresh_interval":"{}"}}}}"#,
        cell.refresh_interval
    );
    let made = cluster.call(0, "PUT", &format!("/{index}"), Some(&create));
    assert_eq!(made.status, 200, "{}", made.text());
    // Warm-up: the shard is taken, published once and copied.
    let body = format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"warm\"}}}}\n{{\"n\":0}}\n");
    wait_for("the first write acks", 60, || {
        cluster
            .call(0, "POST", "/_bulk", Some(&body))
            .text()
            .contains("\"errors\":false")
    });
    let mut owner = None;
    wait_for("the shard has an owner", 30, || {
        owner = cluster.owner_slot(&index, 0);
        owner.is_some()
    });
    let owner = owner.expect("owner");
    // A fresh fleet's first gated commits come up short or find too few
    // candidates until every holder's lease says what it can hold: under
    // enforce the cell starts once a commit has passed the gate (one run found 4
    // shorts, 26 infeasible asks and the first pass about 15 s in).
    if cell.gate == "enforce" {
        wait_for("a commit passes the gate", 180, || {
            number(
                &stats(&cluster, owner, "serverless_copies"),
                "\"serverless_copies\":{",
                "enough",
            )
            .is_some_and(|n| n > 0)
        });
    }
    std::thread::sleep(Duration::from_secs(3));
    let reader = (owner + 1) % 3;
    let figures = run(&cluster, &index, owner, reader, cell, secs);
    if std::env::var_os("REFRESH_GATE_MEASURE_DUMP").is_some() {
        eprintln!("{}", stats(&cluster, owner, "serverless_copies"));
    }
    figures
}
