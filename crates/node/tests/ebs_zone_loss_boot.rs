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
//! holding a holder only. A fourth case starts eight nodes in four zones
//! with degraded epochs off and loses the writer's zone. Each case ends by
//! showing the no-upload check sees a hybrid index's publish.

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
    /// When the last refused write was sent.
    last_refused_sent: Option<Instant>,
}

/// Writes documents 2, 3, ... to `addr` until `stop`, retrying an id
/// until it is acknowledged; only a 2xx counts.
fn write_until(addr: std::net::SocketAddr, stop: &AtomicBool) -> Seen {
    let mut seen = Seen {
        acked: Vec::new(),
        refused: 0,
        other: Vec::new(),
        last_refusal: String::new(),
        last_refused_sent: None,
    };
    let mut id = 2u32;
    while !stop.load(Ordering::Relaxed) {
        let body = format!(r#"{{"n":{id}}}"#);
        let sent = Instant::now();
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
            seen.last_refused_sent = Some(sent);
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    seen
}

/// The node's `serverless_quorum_log` stats.
fn quorum_stats(node: &oss_node::boot::Node) -> String {
    support::request(
        node.addr(),
        "GET",
        "/_nodes/_local/stats/serverless_quorum_log",
        None,
    )
    .text()
}

/// A count under the writer's `degraded` stats, 0 when absent.
fn degraded_count(text: &str, key: &str) -> u64 {
    let Some(at) = text.find("\"degraded\":{") else {
        return 0;
    };
    let part = &text[at..];
    let Some(k) = part.find(&format!("\"{key}\":")) else {
        return 0;
    };
    part[k + key.len() + 3..]
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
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

/// Writes a document to a hybrid index `control` through `addr` and waits
/// until its segment bytes show in a node pack in the bucket at `root` (a
/// small hybrid shard packs), so `pack_objects` is shown to see them.
fn hybrid_uploads(addr: std::net::SocketAddr, root: &std::path::Path) {
    assert!(
        until(30, || support::request(addr, "PUT", "/control", None)
            .status
            == 200),
        "control created"
    );
    assert!(
        until(30, || {
            let put = support::request(addr, "PUT", "/control/_doc/1", Some(br#"{"n":1}"#));
            (200..300).contains(&put.status)
        }),
        "control written"
    );
    assert!(
        until(30, || {
            let _ = support::request(addr, "POST", "/control/_refresh", None);
            !ebs_rig::pack_objects(root).is_empty()
        }),
        "a small hybrid shard's publish shows no node pack: the no-upload check is blind to packs"
    );
}

/// Both tests start six nodes with leases of 3 s: one at a time.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Loses the zone of the shard's writer (`writer_zone`) or of its holder,
/// then brings it back.
///
/// A quorum log epoch wants a replica in each of two zones besides the
/// writer's (ADR 0901). With three zones and a lost writer's zone, a
/// successor opens a degraded epoch, both peers in the one other zone
/// (docs/specs/ebs-zone-loss-writes), and writes resume while the zone is
/// down; with `degraded_zones` off it cannot, and writes are refused with a
/// retryable 503 until the zone returns. A shard whose holder is lost
/// keeps its writer and keeps acknowledging. Nothing acknowledged is lost.
fn lose_zone(writer_zone: bool, zone_count: usize, degraded: bool) {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ebs_rig::ZONES.store(zone_count, Ordering::Relaxed);
    let fleet = zone_count * 2;
    // With three zones and the degraded epoch off no takeover can open an
    // epoch; with it on, or with a fourth zone, one can.
    let blocked = writer_zone && zone_count == 3 && !degraded;
    let mut f = ebs_fleet(fleet);
    if degraded {
        // Back to three zones 2 s after the zone returns, not 30.
        let fast = br#"{"persistent":{"serverless.wal.node_log.quorum.roll_after_seconds":2}}"#;
        let first = f.nodes[0].as_ref().expect("running");
        let set = support::request(first.addr(), "PUT", "/_cluster/settings", Some(fast));
        assert_eq!(set.status, 200, "{}", set.text());
    } else {
        let off = br#"{"persistent":{"serverless.wal.node_log.quorum.degraded_zones":false}}"#;
        let first = f.nodes[0].as_ref().expect("running");
        let set = support::request(first.addr(), "PUT", "/_cluster/settings", Some(off));
        assert_eq!(set.status, 200, "{}", set.text());
        // Every node follows the register within its 100 ms poll.
        std::thread::sleep(Duration::from_secs(1));
    }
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
    let first_after_loss = outage
        .acked
        .iter()
        .find(|(_, at)| *at > dead_at)
        .map(|(_, at)| at.saturating_duration_since(dead_at));
    assert!(
        outage.acked.iter().any(|(_, at)| *at < killed),
        "no document acknowledged before the loss"
    );
    if blocked {
        assert_eq!(
            after_loss, 0,
            "a write acknowledged by a shard with no writer and no third zone"
        );
        // Every refusal is a 503, also one an owner made and a forward
        // carried back. A write in flight when the writer died, applied on
        // the writer's own node, may fail once as a 500 whose cause is the
        // closed replica.
        let odd: Vec<&String> = outage
            .other
            .iter()
            .filter(|o| !(o.starts_with("500") && o.contains("replica was closed")))
            .collect();
        assert!(
            outage.refused > 0 && odd.is_empty(),
            "every refusal is a 503: {} refused, {} closed-replica 500s, others {odd:?}",
            outage.refused,
            outage.other.len() - odd.len()
        );
        assert!(
            outage.last_refusal.contains("node_log_exception")
                || outage.last_refusal.starts_with("503"),
            "writes are refused with a retryable 503: {} refused, last {}",
            outage.refused,
            outage.last_refusal
        );
    } else {
        // A holder's zone leaves the writer alone. A writer's zone: a write
        // the dead writer had in flight fails once, sent before the kill
        // returned. Either its own replica closed under it and it answered
        // a 500, or the crash closed the forward's connection before any
        // answer and the forwarding node answered a 503: the request was
        // sent, so it is not held for a retry the owner may already have
        // applied. Every later write waits for the takeover (the owner-lost
        // wait, docs/specs/zone-loss-takeover Z2) instead of being refused.
        let in_flight = outage.last_refused_sent.is_some_and(|at| at < dead_at)
            && (outage.last_refusal.contains("replica was closed")
                || (outage.last_refusal.starts_with("503")
                    && outage.last_refusal.contains("the forward failed: Io(")));
        assert!(
            (writer_zone || outage.refused == 0)
                && outage.refused <= 1
                && (outage.refused == 0 || in_flight),
            "a write refused: {} refused, last {}, sent {:?} before the kill returned",
            outage.refused,
            outage.last_refusal,
            outage
                .last_refused_sent
                .map(|at| dead_at.saturating_duration_since(at))
        );
        assert!(
            after_loss > 0,
            "no write acknowledged after the loss: {} refused, last {}",
            outage.refused,
            outage.last_refusal
        );
        // A provisional bound: leases of 3 s and a takeover, on one sandbox.
        assert!(
            first_after_loss.is_some_and(|d| d < Duration::from_secs(30)),
            "writes resumed within 30 s of the loss: {first_after_loss:?}"
        );
    }
    let ids: Vec<u32> = outage.acked.iter().map(|(id, _)| *id).collect();
    if writer_zone && zone_count == 3 && degraded {
        let all: Vec<String> = f.live().iter().map(|n| quorum_stats(n)).collect();
        assert!(
            all.iter().any(|t| degraded_count(t, "opens") >= 1),
            "a survivor opened a degraded epoch: {all:?}"
        );
        // docs/specs/ebs-health AC-7, AC-3: the settings poll puts the
        // degraded epoch in the writer's lease, and health turns yellow.
        assert!(
            until(60, || ebs_rig::a_lease_says_degraded(&f.root)),
            "a lease says degraded: {}",
            f.all_stats()
        );
        let health = support::request(addr, "GET", "/_cluster/health", None).text();
        assert!(
            health.contains("\"status\":\"yellow\""),
            "yellow while degraded: {health}"
        );
    }
    if writer_zone && zone_count == 4 {
        // Degraded epochs are off: the successor's epoch has a peer in each
        // of two zones besides its own, which only the fourth zone leaves.
        let all: Vec<String> = f.live().iter().map(|n| quorum_stats(n)).collect();
        assert!(
            all.iter()
                .any(|t| t.contains("\"degraded\":{") && t.contains("\"opens\":")),
            "the degraded counts are shown: {all:?}"
        );
        assert!(
            all.iter().all(|t| degraded_count(t, "opens") == 0),
            "no survivor opened a degraded epoch: {all:?}"
        );
    }
    // Reads of every acknowledged document, from holders alone.
    let _ = support::request(addr, "POST", "/kept/_refresh", None);
    let mut objects_during = support::segment_objects(&f.root, "kept");
    objects_during.extend(ebs_rig::pack_objects(&f.root));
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
    if writer_zone && zone_count == 3 && degraded {
        // Back on three zones: the writer's degraded epoch ends (idle, by its
        // upkeep) once the zone has been back for roll_after (2 s here).
        assert!(
            until(60, || f
                .live()
                .iter()
                .any(|n| degraded_count(&quorum_stats(n), "returns") >= 1)),
            "a degraded epoch went back to three zones: {:?}",
            f.live().iter().map(|n| quorum_stats(n)).collect::<Vec<_>>()
        );
        // The writer that returned opens its next epoch on three zones (an
        // open before a returned replica answers is degraded and returns again).
        assert!(
            until(60, || {
                let put = support::request(addr, "PUT", "/kept/_doc/back", Some(br#"{"n":0}"#));
                last = format!("{} {}", put.status, put.text());
                let three = |t: String| {
                    degraded_count(&t, "returns") >= 1 && t.contains("\"last_open\":false")
                };
                (200..300).contains(&put.status) && f.live().iter().any(|n| three(quorum_stats(n)))
            }),
            "next epoch on three zones: last write {last}; {:?}",
            f.live().iter().map(|n| quorum_stats(n)).collect::<Vec<_>>()
        );
        // docs/specs/ebs-health AC-7: back on three zones, no lease says so.
        assert!(
            until(60, || !ebs_rig::a_lease_says_degraded(&f.root)),
            "no lease says degraded after the return: {}",
            f.all_stats()
        );
    }
    let _ = support::request(addr, "POST", "/kept/_refresh", None);
    let mut objects_after = support::segment_objects(&f.root, "kept");
    objects_after.extend(ebs_rig::pack_objects(&f.root));
    assert!(
        objects_after.is_empty(),
        "segment objects after the zone returned: {objects_after:?}"
    );
    // The check can fail: a hybrid index's publish in the same bucket puts
    // segment bytes where it looks (a small shard's in a node pack).
    hybrid_uploads(addr, &f.root);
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
        "EA-viii zone loss ({}): {} documents acknowledged, {after_loss} after the loss, {} refused, first \
         {:.1}s after the kill; kill returned {:.1}s, lost zone's lines copied up {:.1}s after the kill, first write \
         {:.1}s and settled {:.1}s after the zone returned; segment objects in the bucket: \
         {} then {}",
        if writer_zone && zone_count == 4 {
            "writer's zone, four zones"
        } else if writer_zone && !degraded {
            "writer's zone, degraded epochs off"
        } else if writer_zone {
            "writer's zone"
        } else {
            "holder's zone"
        },
        ids.len(),
        outage.refused,
        first_after_loss.map_or(f64::NAN, |d| d.as_secs_f64()),
        kill_returned.as_secs_f64(),
        repaired.as_secs_f64(),
        resumed.as_secs_f64(),
        settled.as_secs_f64(),
        objects_during.len(),
        objects_after.len(),
    );
}

// docs/specs/ebs-accept AC-9 (EA-viii); docs/specs/ebs-zone-loss-writes AC-1
#[test]
fn a_lost_writer_zone_resumes_writes_on_a_degraded_epoch() {
    lose_zone(true, 3, true);
}

// docs/specs/ebs-zone-loss-writes AC-3
#[test]
fn with_degraded_zones_off_a_lost_writer_zone_refuses_until_it_returns() {
    lose_zone(true, 3, false);
}

// docs/specs/ebs-accept AC-9 (EA-viii)
#[test]
fn a_lost_holder_zone_loses_no_acknowledged_document() {
    lose_zone(false, 3, true);
}

// docs/specs/ebs-accept AC-9 (EA-viii): a fourth zone lets a takeover open
// an epoch on the two zones besides the successor's, so writes resume with
// degraded epochs off.
#[test]
fn a_lost_writer_zone_with_a_fourth_zone_resumes_writes() {
    lose_zone(true, 4, false);
}
