//! docs/specs/ebs-accept AC-9 (EA-viii): with the object store holding no
//! segment blob of an `ebs` index, a zone lost under writes loses no
//! acknowledged document, writes resume on the survivors, the lost zone's
//! shards are copied up to the zones left, and the zone returning with
//! its disks settles with nothing waiting. The test prints the times it
//! saw (provisional: one sandbox, six nodes in one process); the recorded
//! numbers are in docs/specs/ebs-accept/RESULTS.md.
//!
//! Six nodes, two in each of three zones, one shard of two copies in two
//! zones, written through a node outside the zone that is lost: once the
//! zone of the shard's writer (a takeover from holders) and once a zone
//! holding a holder only.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ebs_rig::{Fleet, ebs_fleet, pending, recorded, until};

/// What a writer thread saw: the ids acknowledged, each with its instant,
/// and the last refusal with how many writes were refused.
struct Seen {
    acked: Vec<(u32, Instant)>,
    refused: u32,
    /// Refusals that were not a 503.
    other: Vec<String>,
    last_refusal: String,
}

/// Writes documents 2, 3, ... to `addr` until `stop`, retrying an id
/// until it is acknowledged; only a 2xx counts.
fn write_until(addr: std::net::SocketAddr, stop: &AtomicBool) -> Seen {
    let mut seen = Seen {
        acked: Vec::new(),
        refused: 0,
        other: Vec::new(),
        last_refusal: String::new(),
    };
    let mut id = 2u32;
    while !stop.load(Ordering::Relaxed) {
        let body = format!(r#"{{"n":{id}}}"#);
        let put = support::request(
            addr,
            "PUT",
            &format!("/kept/_doc/{id}"),
            Some(body.as_bytes()),
        );
        if (200..300).contains(&put.status) {
            seen.acked.push((id, Instant::now()));
            id += 1;
        } else {
            seen.refused += 1;
            if put.status != 503 && seen.other.len() < 5 {
                seen.other.push(format!("{} {}", put.status, put.text()));
            }
            seen.last_refusal = format!("{} {}", put.status, put.text());
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    seen
}

/// Whether `node` answers every id of `ids` (and document 1) as found.
fn serves_all(addr: std::net::SocketAddr, ids: &[u32]) -> Result<(), String> {
    for id in std::iter::once(1).chain(ids.iter().copied()) {
        let got = support::request(addr, "GET", &format!("/kept/_doc/{id}"), None);
        if !got.text().contains(r#""found":true"#) {
            return Err(format!("{id}: {} {}", got.status, got.text()));
        }
    }
    Ok(())
}

/// Both tests start six nodes with leases of 3 s: one at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Loses the zone of the shard's writer (`writer_zone`) or of its holder,
/// then brings it back.
///
/// With three zones a quorum log epoch needs a replica in each of the two
/// zones besides the writer's (ADR 0901), so a shard whose writer is lost
/// cannot be taken over until the zone returns: its writes are refused
/// with a retryable 503 and nothing acknowledged is lost. A shard whose
/// holder is lost keeps its writer and its open epoch on two copies, and
/// keeps acknowledging.
fn lose_zone(writer_zone: bool, zone_count: usize) {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ebs_rig::ZONES.store(zone_count, Ordering::Relaxed);
    let fleet = zone_count * 2;
    // With three zones no takeover can open an epoch; with a fourth it can.
    let blocked = writer_zone && zone_count == 3;
    let mut f = ebs_fleet(fleet);
    let lost_zone = Fleet::zone(if writer_zone { f.writer } else { f.holder });
    assert!(
        writer_zone || lost_zone != Fleet::zone(f.writer),
        "the holder is in the writer's zone"
    );
    let lost: Vec<usize> = (0..fleet)
        .filter(|&i| Fleet::zone(i) == lost_zone)
        .collect();
    let client = (0..fleet)
        .find(|&i| Fleet::zone(i) != lost_zone)
        .expect("a survivor");
    let addr = f.nodes[client].as_ref().expect("running").addr();
    let stop = Arc::new(AtomicBool::new(false));
    let writer = {
        let stop = Arc::clone(&stop);
        std::thread::spawn(move || write_until(addr, &stop))
    };
    // Documents flow before the loss.
    std::thread::sleep(Duration::from_secs(3));
    let killed = Instant::now();
    for &i in &lost {
        f.nodes[i].take().expect("running").crash();
    }
    let kill_returned = killed.elapsed();
    let dead_at = Instant::now();

    // The lost zone's lines are copied up to the survivors and cleared,
    // whether or not writes go on.
    let names: Vec<String> = lost.iter().map(|&i| Fleet::name(i).0).collect();
    assert!(
        until(180, || names
            .iter()
            .all(|n| recorded(&f.root, n).is_empty())
            && pending(&f.root).is_empty()),
        "repaired: records {:?}, pending {:?}, stats {}",
        names
            .iter()
            .map(|n| recorded(&f.root, n))
            .collect::<Vec<_>>(),
        pending(&f.root),
        f.all_stats()
    );
    let repaired = killed.elapsed();
    let holding: Vec<usize> = (0..fleet)
        .filter(|&i| Fleet::zone(i) != lost_zone)
        .filter(|&i| {
            recorded(&f.root, &Fleet::name(i).0)
                .iter()
                .any(|l| l.starts_with(&f.uuid))
        })
        .collect();
    let zones: std::collections::BTreeSet<usize> =
        holding.iter().map(|&i| Fleet::zone(i)).collect();
    assert!(
        zones.len() >= 2,
        "two copies in two surviving zones: {holding:?} {}",
        f.all_stats()
    );

    // While the zone is gone: refused writes (writer's zone) or continued
    // ones (holder's zone).
    stop.store(true, Ordering::Relaxed);
    let outage = writer.join().expect("writer thread");
    let after_loss = outage.acked.iter().filter(|(_, at)| *at > dead_at).count();
    assert!(
        outage.acked.iter().any(|(_, at)| *at < killed),
        "no document acknowledged before the loss"
    );
    if blocked {
        assert_eq!(
            after_loss, 0,
            "a write acknowledged by a shard with no writer and no third zone"
        );
        // A write in flight when the writer died fails once as a 500 whose
        // cause is the closed replica; every other refusal is a 503.
        assert!(
            outage.refused > 0
                && outage
                    .other
                    .iter()
                    .all(|o| o.starts_with("500") && o.contains("replica was closed")),
            "every refusal is a 503: {} refused, others {:?}",
            outage.refused,
            outage.other
        );
        assert!(
            outage.last_refusal.contains("node_log_exception")
                || outage.last_refusal.starts_with("503"),
            "writes are refused with a retryable 503: {} refused, last {}",
            outage.refused,
            outage.last_refusal
        );
    } else {
        // A holder's zone leaves the writer alone; a writer's zone is
        // refused (and retried) only while the takeover runs.
        assert!(
            writer_zone || outage.refused == 0,
            "a write refused: {}",
            outage.last_refusal
        );
        assert!(
            after_loss > 0,
            "no write acknowledged after the loss: {} refused, last {}",
            outage.refused,
            outage.last_refusal
        );
    }
    let ids: Vec<u32> = outage.acked.iter().map(|(id, _)| *id).collect();
    // Reads of every acknowledged document, from holders alone.
    let _ = support::request(addr, "POST", "/kept/_refresh", None);
    let objects_during = support::segment_objects(&f.root, "kept");
    assert!(
        objects_during.is_empty(),
        "segment objects after writes through a zone loss: {objects_during:?}"
    );
    let mut seen = serves_all(addr, &ids);
    if seen.is_err() {
        until(60, || {
            seen = serves_all(addr, &ids);
            seen.is_ok()
        });
    }
    assert!(
        seen.is_ok(),
        "a survivor lost an acknowledged document of {}: {seen:?}",
        ids.len()
    );

    // The zone returns with its disks: writes go on, nothing waits, and
    // every acknowledged document is served with the object store holding
    // no segment object (an ebs publish uploads none).
    for &i in &lost {
        f.restart(i);
    }
    let returned = Instant::now();
    let back = f.nodes[lost[0]].as_ref().expect("restarted").addr();
    let mut last = String::new();
    assert!(
        until(180, || {
            let put = support::request(addr, "PUT", "/kept/_doc/last", Some(br#"{"n":0}"#));
            last = format!("{} {}", put.status, put.text());
            (200..300).contains(&put.status)
        }),
        "writes never resumed after the zone returned: {last}; {}",
        f.all_stats()
    );
    let resumed = returned.elapsed();
    assert!(
        until(120, || {
            pending(&f.root).is_empty()
                && f.live().iter().all(|n| {
                    let text = ebs_rig::stats(n);
                    !text.contains("\"ebs_waiting\":") || text.contains("\"ebs_waiting\":0")
                })
                && f.live()
                    .iter()
                    .any(|n| ebs_rig::stats(n).contains("\"ebs_waiting\":0"))
        }),
        "settled: pending {:?}, stats {}",
        pending(&f.root),
        f.all_stats()
    );
    let settled = returned.elapsed();
    let _ = support::request(addr, "POST", "/kept/_refresh", None);
    let objects_after = support::segment_objects(&f.root, "kept");
    assert!(
        objects_after.is_empty(),
        "segment objects after the zone returned: {objects_after:?}"
    );
    for (name, at) in [("survivor", addr), ("returned", back)] {
        let mut seen = serves_all(at, &ids);
        if seen.is_err() {
            // A node just restarted may still be opening the shard.
            until(60, || {
                seen = serves_all(at, &ids);
                seen.is_ok()
            });
        }
        assert!(
            seen.is_ok(),
            "{name} lost an acknowledged document of {}: {seen:?}",
            ids.len()
        );
    }
    println!(
        "EA-viii zone loss ({}): {} documents acknowledged, {after_loss} after the loss, {} refused; \
         kill returned {:.1}s, lost zone's lines copied up {:.1}s after the kill, first write \
         {:.1}s and settled {:.1}s after the zone returned; segment objects in the bucket: \
         {} then {}",
        if writer_zone && zone_count == 4 {
            "writer's zone, four zones"
        } else if writer_zone {
            "writer's zone"
        } else {
            "holder's zone"
        },
        ids.len(),
        outage.refused,
        kill_returned.as_secs_f64(),
        repaired.as_secs_f64(),
        resumed.as_secs_f64(),
        settled.as_secs_f64(),
        objects_during.len(),
        objects_after.len(),
    );
}

// docs/specs/ebs-accept AC-9 (EA-viii)
#[test]
fn a_lost_writer_zone_loses_no_acknowledged_document() {
    lose_zone(true, 3);
}

// docs/specs/ebs-accept AC-9 (EA-viii)
#[test]
fn a_lost_holder_zone_loses_no_acknowledged_document() {
    lose_zone(false, 3);
}

// docs/specs/ebs-accept AC-9 (EA-viii): a fourth zone lets a takeover open
// an epoch on the two zones besides the successor's, so writes resume.
#[test]
fn a_lost_writer_zone_with_a_fourth_zone_resumes_writes() {
    lose_zone(true, 4);
}
