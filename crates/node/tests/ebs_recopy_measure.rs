//! docs/specs/ebs-recopy-time AC-1: how long a lost zone's holder copies
//! take to come back, run by hand (`cargo test --release -p oss-node
//! --all-features --test ebs_recopy_measure -- --ignored --nocapture`; one
//! cell by its row from `RECOPY_MEASURE_ONLY`, each cell
//! `RECOPY_MEASURE_REPEAT` times; `RECOPY_MEASURE_STREAM_MIB` sets the
//! stream rate in MiB/s instead of `STREAM_RATE`, and
//! `RECOPY_MEASURE_BULK_WORKERS` the holders' bulk lane workers). Row 4 sets
//! one warm spare on the index and counts the shards the lost zone leaves
//! with no holder (docs/specs/ebs-recopy-time AC-8).
//!
//! Six nodes in three zones over the S3 emulator behind its HTTP front end
//! with the Java shell's latency profile, a GET's body streamed at
//! `STREAM_RATE`, holders paced at `PACE`, scaled down from S3's tens of
//! MiB/s a stream and 128 MiB/s a node so the bytes stay small. Shards are
//! filled and published under `enforce` (writer plus one holder), then one
//! zone's two nodes are killed and the repair walk (`hybrid`) copies their
//! shards back while a writer publishes an active index through the gate.
//! Provisional: one sandbox, every node in one process.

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

mod recopy_rig;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use oss_blob::S3Op;
use probe::{ms, percentile};
use recopy_rig::{answered, bare_after, copies_stats, doc, du, summed};
use suite_rig::{Cluster, request, wait_for};

/// A holder's pace, bytes a second (`indices.replication.max_bytes_per_sec`).
const PACE: u64 = 8 << 20;

/// One GET's body rate in the emulator.
const STREAM_RATE: u64 = 2 << 20;

/// Lease lifetime, milliseconds.
const TTL_MS: u64 = 3_000;

/// The repair's grace after a lease runs out, as stock writes it.
const GRACE: &str = "1s";

/// The longest a cell's repair may take before the cell gives up.
const REPAIR_LIMIT: Duration = Duration::from_secs(600);

/// The nodes and their zones, by slot.
const NODES: [(&str, &str); 6] = [
    ("n1", "az1"),
    ("n2", "az2"),
    ("n3", "az3"),
    ("n4", "az1"),
    ("n5", "az2"),
    ("n6", "az3"),
];

/// One row: shards of an index each, their bytes, whether a writer
/// publishes meanwhile, and the warm spares the index asks.
#[derive(Clone, Copy)]
struct Cell {
    shards: usize,
    shard_bytes: usize,
    load: bool,
    spare: usize,
}

const CELLS: [Cell; 5] = [
    Cell {
        shards: 24,
        shard_bytes: 1 << 20,
        load: true,
        spare: 0,
    },
    Cell {
        shards: 8,
        shard_bytes: 24 << 20,
        load: true,
        spare: 0,
    },
    Cell {
        shards: 8,
        shard_bytes: 24 << 20,
        load: false,
        spare: 0,
    },
    // More repair copies over the repair than a holder's lane workers
    // (docs/specs/ebs-recopy-time AC-6).
    Cell {
        shards: 96,
        shard_bytes: 1 << 20,
        load: true,
        spare: 0,
    },
    // Row 0 with one warm spare set by the index, the cluster's at 0
    // (docs/specs/ebs-recopy-time AC-8).
    Cell {
        shards: 24,
        shard_bytes: 1 << 20,
        load: true,
        spare: 1,
    },
];

/// What a cell measured.
#[derive(Default)]
struct Figures {
    held: usize,
    bare: usize,
    spares: u64,
    spares_confirmed: u64,
    lost_bytes: u64,
    first_pending: Duration,
    repaired: Option<Duration>,
    range_gets: u64,
    gets: u64,
    deletes: u64,
    bytes_read: u64,
    busy: u64,
    resent: u64,
    walk_copied: u64,
    before: Vec<Duration>,
    during: Vec<Duration>,
    publish_failed: u64,
}

fn fleet(dir: &Path) -> Cluster {
    let mut cluster = Cluster::new(TTL_MS, 1, false).expect("the emulator");
    // Stock's byte sizes need a unit: a bare number is refused and the
    // default pace (128 MiB/s) taken.
    let pace = format!("{}b", PACE);
    for (key, value) in [
        ("cluster.routing.allocation.disk.threshold_enabled", "false"),
        ("cluster.routing.allocation.awareness.attributes", "zone"),
        ("serverless.copies.holder.enabled", "true"),
        ("serverless.copies.min", "2"),
        ("serverless.copies.min_zones", "2"),
        ("serverless.copies.publish_gate", "enforce"),
        ("serverless.copies.repair", "hybrid"),
        ("serverless.copies.repair.give_up_millis", "3600000"),
        ("serverless.search.refresh_visibility", "owner"),
        (
            "cluster.routing.allocation.unassigned.node_left.delayed_timeout",
            GRACE,
        ),
        ("indices.replication.max_bytes_per_sec", pace.as_str()),
    ] {
        cluster.put_setting(key, value);
    }
    // `RECOPY_MEASURE_BULK_WORKERS` sets the holders' bulk lane workers.
    if let Ok(workers) = std::env::var("RECOPY_MEASURE_BULK_WORKERS") {
        cluster.put_setting("serverless.copies.confirm.bulk_workers", &workers);
    }
    cluster.set_stream_rate(stream_rate());
    for (id, zone) in NODES {
        let copies = dir.join(id);
        cluster.set("OSS_LOCAL_COPY_DIR", &copies.display().to_string());
        cluster.set("OSS_LOCAL_COPY_BYTES", "4294967296");
        cluster.set("OSS_LOCAL_COPY_MAX_EXTENTS", "100000");
        cluster.set("OSS_NODE_ATTR_ZONE", zone);
        cluster.add(id);
    }
    wait_for("every node sees six", 90, || {
        (0..NODES.len()).all(|s| cluster.nodes_seen(s) == 6)
    });
    cluster
}

/// Fills `index`'s `shard` count of shards with about `bytes` each and
/// publishes them through the gate.
fn fill(cluster: &Cluster, index: &str, cell: Cell) {
    // The spare count is the index's own, read from the writer's cache.
    let spare = if cell.spare > 0 {
        format!(r#","index.serverless.copies.spare":"{}""#, cell.spare)
    } else {
        String::new()
    };
    let create = format!(
        r#"{{"settings":{{"number_of_shards":{},"refresh_interval":"-1","index.unassigned.node_left.delayed_timeout":"{GRACE}"{spare}}}}}"#,
        cell.shards
    );
    let made = cluster.call(0, "PUT", &format!("/{index}"), Some(&create));
    assert_eq!(made.status, 200, "{}", made.text());
    let doc_bytes = 16 << 10;
    let docs = cell.shards * cell.shard_bytes / doc_bytes;
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let per_bulk = (4 << 20) / doc_bytes;
    let mut n = 0;
    while n < docs {
        let mut body = String::with_capacity(per_bulk * (doc_bytes + 64));
        for _ in 0..per_bulk.min(docs - n) {
            body.push_str(&format!(
                "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{n}\"}}}}\n"
            ));
            body.push_str(&doc(&mut seed, doc_bytes));
            body.push('\n');
            n += 1;
        }
        wait_for("a fill bulk acks", 120, || {
            answered(|| {
                cluster
                    .call(0, "POST", "/_bulk", Some(&body))
                    .text()
                    .contains("\"errors\":false")
            })
        });
    }
    let ok = format!(
        r#""_shards":{{"total":{},"successful":{}"#,
        cell.shards, cell.shards
    );
    wait_for("the fill publishes past the gate", 600, || {
        answered(|| {
            cluster
                .call(0, "POST", &format!("/{index}/_refresh"), None)
                .text()
                .contains(&ok)
        })
    });
}

/// One active-index publish through the gate on the node at `addr`: a
/// write, then a refresh that publishes (`owner` visibility); its time,
/// `None` when refused.
fn publish(addr: std::net::SocketAddr, n: u64) -> Option<Duration> {
    let body = format!("{{\"index\":{{\"_index\":\"active\",\"_id\":\"{n}\"}}}}\n{{\"n\":{n}}}\n");
    let wrote = request(addr, "POST", "/_bulk", Some(body.as_bytes()));
    if !wrote.text().contains("\"errors\":false") {
        return None;
    }
    let started = Instant::now();
    let refreshed = request(addr, "POST", "/active/_refresh", None);
    refreshed
        .text()
        .contains(r#""successful":1"#)
        .then(|| started.elapsed())
}

fn measure(i: usize, cell: Cell) -> Figures {
    let dir = oss_testkit::TempDir::new(&format!("ebs-recopy-{i}"));
    let mut cluster = fleet(dir.path());
    fill(&cluster, "cold", cell);
    // Spares answer after the round: wait for those asked to confirm, at
    // most 60 s (an ask a newer commit replaced never confirms, so the cap
    // is what ends the wait when any did not).
    let asked = Instant::now();
    let (mut spares, mut confirmed) = (0, 0);
    while asked.elapsed() < Duration::from_secs(60) {
        let stats = copies_stats(&cluster);
        spares = summed(&stats, "", "spares");
        confirmed = summed(&stats, "", "spares_confirmed");
        if confirmed >= spares {
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    let made = cluster.call(
        0,
        "PUT",
        "/active",
        Some(r#"{"settings":{"number_of_shards":1,"refresh_interval":"-1"}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let mut owner = None;
    wait_for("the active shard publishes", 60, || {
        let _ = publish(cluster.node(0).addr(), 0);
        owner = cluster.owner_slot("active", 0);
        owner.is_some()
    });
    let owner = owner.expect("an owner");
    // The zone killed holds neither the active writer nor slot 0.
    let lost_zone = ["az3", "az2", "az1"]
        .into_iter()
        .find(|z| NODES[owner].1 != *z && NODES[0].1 != *z)
        .expect("a zone");
    let killed: Vec<usize> = (0..NODES.len())
        .filter(|s| NODES[*s].1 == lost_zone)
        .collect();
    let (held, bare) = bare_after(&cluster, &NODES, "cold", lost_zone);
    let mut f = Figures {
        held,
        bare,
        spares,
        spares_confirmed: confirmed,
        lost_bytes: killed
            .iter()
            .map(|s| du(&dir.path().join(NODES[*s].0).join("extents.v2")))
            .sum(),
        ..Figures::default()
    };

    // Publishes of the active index, before and during the repair, on a
    // thread of their own that holds only the writer's address.
    let stop = Arc::new(AtomicBool::new(false));
    let lost = Arc::new(AtomicBool::new(false));
    let stats_before = copies_stats(&cluster);
    let (gets_before, bytes_before) = (cluster.sent(S3Op::GetRange), cluster.sent_total().1);
    let (whole_before, deletes_before) = (cluster.sent(S3Op::Get), cluster.sent(S3Op::Delete));
    let publisher = cell.load.then(|| {
        let (addr, stop, lost) = (cluster.node(owner).addr(), stop.clone(), lost.clone());
        let handle = std::thread::spawn(move || {
            let (mut samples, mut failed, mut n) = (Vec::new(), 0u64, 1);
            while !stop.load(Ordering::SeqCst) {
                let took = publish(addr, n);
                match took {
                    Some(t) => samples.push((lost.load(Ordering::SeqCst), t)),
                    None => failed += 1,
                }
                n += 1;
                std::thread::sleep(Duration::from_millis(500));
            }
            (samples, failed)
        });
        std::thread::sleep(Duration::from_secs(15));
        handle
    });
    let killed_at = Instant::now();
    lost.store(true, Ordering::SeqCst);
    // Only a node that held copies has a record to repair.
    let dead: Vec<String> = killed
        .iter()
        .filter(|s| du(&dir.path().join(NODES[**s].0).join("pins.v2")) > 0)
        .map(|s| NODES[*s].0.to_owned())
        .collect();
    // A node's drop can wait out a copy ask's deadline: the kills run
    // detached, so the repair is timed from the kill, not from the drops'
    // end.
    let kills: Vec<_> = killed.iter().map(|s| cluster.kill_detached(*s)).collect();
    // `RECOPY_MEASURE_DUMP` prints the live nodes' repair stats every 5 s.
    let dump = std::env::var_os("RECOPY_MEASURE_DUMP").is_some();
    let mut seen = vec![false; dead.len()];
    while killed_at.elapsed() <= REPAIR_LIMIT {
        let pending = cluster.pending_repairs();
        for (d, id) in dead.iter().enumerate() {
            if pending.contains(id) && !seen[d] {
                seen[d] = true;
                if f.first_pending.is_zero() {
                    f.first_pending = killed_at.elapsed();
                }
            }
        }
        // A node added and removed between two polls is never seen in the
        // register; the coordinators' cleared counts stand in for it.
        let cleared = summed(&copies_stats(&cluster), "\"repair\":", "cleared");
        let all_seen = seen.iter().all(|s| *s) || cleared >= dead.len() as u64;
        if all_seen && dead.iter().all(|id| !pending.contains(id)) {
            f.repaired = Some(killed_at.elapsed());
            break;
        }
        if dump && killed_at.elapsed().as_millis() % 5_000 < 500 {
            for t in copies_stats(&cluster) {
                if let Some(at) = t.find("\"serverless_copies\":") {
                    eprintln!("{:.1}s {}", killed_at.elapsed().as_secs_f64(), &t[at..]);
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    stop.store(true, Ordering::SeqCst);
    for kill in kills {
        kill.join().expect("a kill");
    }
    let (samples, failed) =
        publisher.map_or_else(|| (Vec::new(), 0), |h| h.join().expect("the publisher"));
    let stats_after = copies_stats(&cluster);
    f.range_gets = cluster.sent(S3Op::GetRange) - gets_before;
    f.gets = cluster.sent(S3Op::Get) - whole_before;
    f.deletes = cluster.sent(S3Op::Delete) - deletes_before;
    f.bytes_read = cluster.sent_total().1 - bytes_before;
    f.busy = summed(&stats_after, "", "busy").saturating_sub(summed(&stats_before, "", "busy"));
    f.resent = summed(&stats_after, "", "resent_whole").saturating_sub(summed(
        &stats_before,
        "",
        "resent_whole",
    ));
    f.walk_copied = summed(&stats_after, "\"walk\":", "copied");
    f.publish_failed = failed;
    for (during, t) in samples {
        if during {
            f.during.push(t);
        } else {
            f.before.push(t);
        }
    }
    f.before.sort();
    f.during.sort();
    f
}

fn print(cell: Cell, run: usize, f: &Figures) {
    // Four holders survive, each copying at the pace at best.
    let floor = f.lost_bytes as f64 / (4.0 * PACE as f64);
    let repaired = f.repaired.map_or(f64::NAN, |d| d.as_secs_f64());
    println!(
        "| {} x {} MiB | {} | {} | {} / {} | {} / {} | {} | {:.1} | {:.1} | {:.1} | {:.1} | {:.1} | {} | {} / {} | {:.1} | {} / {} | {} | {:.0} / {:.0} ({}) | {:.0} / {:.0} ({}) | {} |",
        cell.shards,
        cell.shard_bytes >> 20,
        if cell.load { "on" } else { "off" },
        cell.spare,
        f.spares,
        f.spares_confirmed,
        f.bare,
        f.held,
        run,
        f.lost_bytes as f64 / f64::from(1 << 20),
        f.first_pending.as_secs_f64(),
        repaired,
        floor,
        repaired / floor,
        f.range_gets,
        f.gets,
        f.deletes,
        f.bytes_read as f64 / f64::from(1 << 20),
        f.busy,
        f.resent,
        f.walk_copied,
        ms(percentile(&f.before, 50)),
        ms(percentile(&f.before, 99)),
        f.before.len(),
        ms(percentile(&f.during, 50)),
        ms(percentile(&f.during, 99)),
        f.during.len(),
        f.publish_failed,
    );
}

/// The emulator's per-GET stream rate: `RECOPY_MEASURE_STREAM_MIB` MiB/s
/// when set, else `STREAM_RATE`.
fn stream_rate() -> u64 {
    std::env::var("RECOPY_MEASURE_STREAM_MIB")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(STREAM_RATE, |mib| mib << 20)
}

#[test]
#[ignore = "a measurement, run by hand"]
fn a_lost_zones_copies_come_back() {
    let only: Option<usize> = std::env::var("RECOPY_MEASURE_ONLY")
        .ok()
        .and_then(|v| v.parse().ok());
    let repeat: usize = std::env::var("RECOPY_MEASURE_REPEAT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    println!(
        "pace {} MiB/s a holder, stream {} MiB/s a GET, lease {} ms, grace {GRACE}; provisional",
        PACE >> 20,
        stream_rate() >> 20,
        TTL_MS
    );
    println!(
        "| shards | load | spare | spares asked / confirmed | shards left bare / held | run | lost MiB | pending at s | repaired at s | floor s | ratio | range GETs | GETs / DELETEs | MiB read | busy / whole resent | walk copied | publish before p50 / p99 ms (n) | during p50 / p99 ms (n) | publish failed |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for (i, cell) in CELLS.iter().enumerate() {
        if only.is_some_and(|o| o != i) {
            continue;
        }
        for run in 0..repeat {
            let f = measure(i * 100 + run, *cell);
            print(*cell, run, &f);
        }
    }
}
