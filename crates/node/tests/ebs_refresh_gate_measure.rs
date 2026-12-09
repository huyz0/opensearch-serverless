//! docs/specs/ebs-refresh-gate AC-5: refresh, visibility and keep figures
//! for each copy-gate mode and refresh visibility at three write rates, run
//! by hand (`cargo test --release -p oss-node --all-features --test
//! ebs_refresh_gate_measure -- --ignored --nocapture`; seconds a cell from
//! `REFRESH_GATE_MEASURE_SECS`, default 30). Three nodes in two zones over
//! the S3 emulator behind its HTTP front end with the Java shell's latency
//! profile. Provisional: one sandbox, every node in one process.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
// A by-hand measurement: counts, rates and times in plain arithmetic.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod suite_rig;

#[path = "refresh_gate_rig/mod.rs"]
mod probe;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::S3Op;
use probe::{Acks, cpu_seconds, ms, number, percentile};
use suite_rig::{Cluster, request, wait_for};

/// One cell's settings.
#[derive(Clone, Copy)]
struct Cell {
    gate: &'static str,
    visibility: &'static str,
    docs_per_sec: u64,
    /// The holders' copy pace (`indices.replication.max_bytes_per_sec`).
    pace: Option<&'static str>,
}

fn stats(cluster: &Cluster, slot: usize, section: &str) -> String {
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
struct Figures {
    rate: f64,
    refresh: Vec<Duration>,
    refresh_failed: u64,
    fell_back: u64,
    elapsed: f64,
    visible: Vec<Duration>,
    keep_age: Vec<Duration>,
    kept_records: u64,
    kept_bytes: u64,
    dropped: u64,
    commits: u64,
    gate_millis: Option<(u64, u64)>,
    short: u64,
    busy: u64,
    gets: u64,
    puts: u64,
    cpu: f64,
}

/// Writes `cell.docs_per_sec` documents a second into `index` through the
/// owner's node for `secs`, refreshing once a second, while probes sample
/// a non-owner node's count and the owner's keep.
fn run(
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
    let first_seen = Mutex::new(None);
    let cpu0 = cpu_seconds();
    let acks = Arc::new(Acks::default());
    let next_id = Arc::new(AtomicU64::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let started = Instant::now();
    let end = started + Duration::from_secs(secs);
    let figures = std::thread::scope(|s| {
        for t in 0..threads {
            let (acks, next_id) = (Arc::clone(&acks), Arc::clone(&next_id));
            s.spawn(move || {
                let mut due = started + period.mul_f64(t as f64 / threads as f64);
                while Instant::now() < end {
                    if let Some(wait) = due.checked_duration_since(Instant::now()) {
                        std::thread::sleep(wait);
                    }
                    due += period;
                    let first = next_id.fetch_add(each, Ordering::SeqCst);
                    let mut body = String::new();
                    for id in first..first + each {
                        body.push_str(&format!(
                            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id},\"text\":\"{}\"}}\n",
                            "x".repeat(200)
                        ));
                    }
                    let reply = request(addr, "POST", "/_bulk", Some(body.as_bytes()));
                    if reply.status == 200 && reply.text().contains("\"errors\":false") {
                        acks.acked(each);
                    }
                }
            });
        }
        // One refresh a second, through the owner.
        let refreshes = s.spawn(|| {
            let (mut took, mut failed) = (Vec::new(), 0u64);
            let ok = r#"{"_shards":{"total":1,"successful":1,"failed":0}}"#;
            while Instant::now() < end {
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
                while Instant::now() < give_up && !stop.load(Ordering::Relaxed) {
                    let reply = request(reader_addr, "GET", &format!("/{index}/_count"), None);
                    if number(&reply.text(), "{", "count").is_some_and(|c| c >= n) {
                        took.push(at.elapsed());
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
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
    }
}

fn print(cell: Cell, f: &Figures) {
    let per = |n: u64| {
        if f.commits == 0 {
            "-".to_owned()
        } else {
            format!("{:.1}", n as f64 / f.commits as f64)
        }
    };
    let gate = f.gate_millis.map_or_else(
        || "-".to_owned(),
        |(millis, commits)| format!("{:.0}", millis as f64 / commits as f64),
    );
    println!(
        "| {} | {} | {}{} | {:.0} | {:.0} / {:.0} | {}/{}/{} | {:.0} / {:.0} | {:.0} / {:.0} | {} / {} KiB | {} | {} | {} | {}/{} | {} / {} | {:.1} / {:.1} | {:.1} |",
        cell.gate,
        cell.visibility,
        cell.docs_per_sec,
        cell.pace
            .map_or(String::new(), |p| format!(" (holder {p}/s)")),
        f.rate,
        ms(percentile(&f.refresh, 50)),
        ms(percentile(&f.refresh, 99)),
        f.fell_back,
        f.refresh_failed,
        f.refresh.len(),
        ms(percentile(&f.visible, 50)),
        ms(percentile(&f.visible, 99)),
        ms(percentile(&f.keep_age, 99)),
        ms(f.keep_age.last().copied().unwrap_or_default()),
        f.kept_records,
        f.kept_bytes / 1024,
        f.dropped,
        f.commits,
        gate,
        f.short,
        f.busy,
        per(f.gets),
        per(f.puts),
        f.gets as f64 / f.elapsed,
        f.puts as f64 / f.elapsed,
        f.cpu,
    );
}

/// Three nodes in two zones over a fresh emulator, `cell`'s modes in the
/// register they start from, two copies in two zones.
fn fleet(dir: &std::path::Path, cell: Cell) -> Cluster {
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

#[test]
#[ignore = "measurement, run by hand"]
fn refresh_visibility_and_keep_under_each_gate_mode_and_rate() {
    let secs: u64 = std::env::var("REFRESH_GATE_MEASURE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let mut cells = Vec::new();
    for gate in ["off", "observe", "enforce"] {
        for visibility in ["everywhere", "owner"] {
            for docs_per_sec in [10, 100, 1000] {
                cells.push(Cell {
                    gate,
                    visibility,
                    docs_per_sec,
                    pace: None,
                });
            }
        }
    }
    cells.push(Cell {
        gate: "enforce",
        visibility: "everywhere",
        docs_per_sec: 1000,
        pace: Some("256kb"),
    });
    println!(
        "seconds a cell: {secs}; latency: the Java shell profile (GET 20-30 ms, PUT 40-60 ms)"
    );
    println!(
        "| gate | visibility | docs/s | acked/s | refresh p50 / p99 ms | fell back / failed / refreshes | visible p50 / p99 ms | keep age p99 / max ms | kept max records / bytes | dropped | commits | gate ms a commit | short/busy | GETs / PUTs a commit | GETs / PUTs a second | CPU s a node |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    // `REFRESH_GATE_MEASURE_ONLY` runs one cell, by its row from 0, and
    // `REFRESH_GATE_MEASURE_FROM` the cells from one on.
    let row = |key: &str| {
        std::env::var(key)
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
    };
    let (only, from) = (
        row("REFRESH_GATE_MEASURE_ONLY"),
        row("REFRESH_GATE_MEASURE_FROM"),
    );
    for (i, cell) in cells.iter().enumerate() {
        if only.is_some_and(|o| o != i) || from.is_some_and(|f| i < f) {
            continue;
        }
        // A fresh fleet a cell: the keep, its high marks and the CPU are
        // the cell's own.
        let dir = oss_testkit::TempDir::new(&format!("ebs-refresh-gate-measure-{i}"));
        let cluster = fleet(dir.path(), *cell);
        let index = format!("cell{i}");
        let create = br#"{"settings":{"number_of_shards":1,"refresh_interval":"1s"}}"#;
        let made = cluster.call(
            0,
            "PUT",
            &format!("/{index}"),
            Some(std::str::from_utf8(create).unwrap()),
        );
        assert_eq!(made.status, 200, "{}", made.text());
        // Warm-up: the shard is taken, published once and copied.
        let body =
            format!("{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"warm\"}}}}\n{{\"n\":0}}\n");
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
        let figures = run(&cluster, &index, owner, reader, *cell, secs);
        print(*cell, &figures);
        if std::env::var_os("REFRESH_GATE_MEASURE_DUMP").is_some() {
            eprintln!("{}", stats(&cluster, owner, "serverless_copies"));
        }
    }
}
