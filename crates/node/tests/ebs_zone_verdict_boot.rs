//! docs/specs/zone-loss-takeover AC-7: a zone lost to timeouts, not
//! refusals. The lost zone's transport ports stay bound and never answer
//! (a black hole: a connect completes, no handshake ever comes back), early
//! revoke is off, and leases live 60 s. With heartbeat verdicts and
//! `serverless.lease.heartbeat.zone_verdict` on, the lost writer's lease is
//! revoked before it would expire; with heartbeats off it only expires. The
//! test prints the times it saw (provisional: one sandbox, twelve nodes in
//! one process).
//!
//! Twelve nodes, four in each of three zones, one `ebs` shard written
//! through a node outside the writer's zone, which is lost.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
// ARITH: test offsets, counts and deadlines are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

#[path = "support/mod.rs"]
mod support;

mod ebs_rig;

use std::net::TcpListener;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use ebs_rig::{Fleet, ebs_fleet, until};
use oss_format::NodeLease;

static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

const FLEET: usize = 12;

/// The lease node `id` holds in the store now.
fn lease(f: &Fleet, id: &str) -> NodeLease {
    let mut buf = vec![0u8; oss_format::MAX_LEASE_BYTES];
    let read = f
        .store
        .read_register(&format!("cluster/members/lease-{id}"), &mut buf)
        .expect("readable")
        .expect("a lease");
    NodeLease::parse(&buf[..read.len]).expect("parses")
}

/// What happened after the zone went silent, from the kill.
struct Outcome {
    /// When the writer's lease was last renewed, before the kill.
    renewed_before: Duration,
    /// When the writer's lease read revoked, if it was.
    revoked_after: Option<Duration>,
    /// When the first write after the kill was acknowledged.
    resumed_after: Duration,
}

/// Loses the writer's zone to timeouts with `verdict` heartbeats on or off.
fn lose_zone_silently(verdict: bool) -> Outcome {
    let _one = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ebs_rig::ZONES.store(3, Ordering::Relaxed);
    ebs_rig::LEASE_TTL_MILLIS.store(60_000, Ordering::Relaxed);
    {
        let mut extra = ebs_rig::EXTRA
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        extra.clear();
        extra.push(("serverless.lease.early_revoke", "false"));
        let (mode, zones) = if verdict {
            ("verdict", "true")
        } else {
            ("off", "false")
        };
        extra.push(("serverless.lease.heartbeat", mode));
        extra.push(("serverless.lease.heartbeat.zone_verdict", zones));
    }
    let mut f = ebs_fleet(FLEET);
    let lost_zone = Fleet::zone(f.writer);
    let lost: Vec<usize> = (0..FLEET)
        .filter(|&i| Fleet::zone(i) == lost_zone)
        .collect();
    let client = (0..FLEET)
        .find(|&i| Fleet::zone(i) != lost_zone)
        .expect("a survivor");
    let addr = f.nodes[client].as_ref().expect("running").addr();
    let writer_id = Fleet::name(f.writer).0;
    // Every node answers heartbeats before the loss: wait out a few rounds.
    std::thread::sleep(Duration::from_secs(if verdict { 20 } else { 3 }));
    let addresses: Vec<String> = lost
        .iter()
        .map(|&i| lease(&f, &Fleet::name(i).0).address)
        .collect();
    let stop = Arc::new(AtomicBool::new(false));
    // Each acknowledged write: when it was sent and when it was answered.
    let acked: Arc<std::sync::Mutex<Vec<(Instant, Instant)>>> = Arc::default();
    let unanswered = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let writing = {
        let (stop, acked) = (Arc::clone(&stop), Arc::clone(&acked));
        let unanswered = Arc::clone(&unanswered);
        std::thread::spawn(move || {
            let mut id = 2u32;
            while !stop.load(Ordering::Relaxed) {
                let body = format!(r#"{{"n":{id}}}"#);
                let started = Instant::now();
                // A write that waits past the client's 30 s read timeout
                // has no answer to parse: count it as not acknowledged.
                let put = std::panic::catch_unwind(|| {
                    support::request(
                        addr,
                        "PUT",
                        &format!("/kept/_doc/{id}"),
                        Some(body.as_bytes()),
                    )
                    .status
                });
                if put.is_err() {
                    unanswered.fetch_add(1, Ordering::Relaxed);
                }
                if put.is_ok_and(|status| (200..300).contains(&status)) {
                    acked.lock().unwrap().push((started, Instant::now()));
                    id += 1;
                } else {
                    std::thread::sleep(Duration::from_millis(100));
                }
            }
        })
    };
    std::thread::sleep(Duration::from_secs(2));
    let before = lease(&f, &writer_id);
    let killed = Instant::now();
    let wall_killed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("after the epoch")
        .as_millis() as i64;
    for &i in &lost {
        f.nodes[i].take().expect("running").crash();
    }
    // The zone's ports stay bound and never answer: no refusal anywhere.
    let holes: Vec<TcpListener> = addresses
        .iter()
        .map(|a| TcpListener::bind(a.as_str()).expect("the port is free again"))
        .collect();
    let renewed_before =
        Duration::from_millis((wall_killed - before.renewed_at_millis(60_000)).max(0) as u64);
    let mut revoked_after = None;
    // A write sent after the kill settled in flight, acknowledged: writes
    // resumed. Watch the lease until it is revoked or has expired.
    let sent_after = killed + Duration::from_secs(1);
    let resumed = until(120, || {
        if revoked_after.is_none() && lease(&f, &writer_id).revoked {
            revoked_after = Some(killed.elapsed());
        }
        let back = acked
            .lock()
            .unwrap()
            .iter()
            .any(|(sent, _)| *sent > sent_after);
        back && (revoked_after.is_some() || killed.elapsed() > Duration::from_secs(70))
    });
    let resumed_after = killed.elapsed();
    stop.store(true, Ordering::Relaxed);
    writing.join().expect("writer thread");
    drop(holes);
    assert!(resumed, "writes never resumed: {}", f.all_stats());
    let first = acked
        .lock()
        .unwrap()
        .iter()
        .find(|(sent, _)| *sent > sent_after)
        .map(|(_, at)| at.duration_since(killed))
        .unwrap_or(resumed_after);
    let per_second: Vec<usize> = (0..12)
        .map(|s| {
            acked
                .lock()
                .unwrap()
                .iter()
                .filter(|(_, at)| at.duration_since(killed).as_secs() == s && *at > killed)
                .count()
        })
        .collect();
    println!(
        "acks a second after the kill: {per_second:?}, writer {writer_id}, writes unanswered in 30 s: {}",
        unanswered.load(Ordering::Relaxed)
    );
    println!(
        "zone lost silently, verdict {verdict}: writer's last renewal {:.1}s before the kill, \
         lease revoked {}, first write after the kill acknowledged at {:.1}s",
        renewed_before.as_secs_f64(),
        revoked_after.map_or("never".to_owned(), |d| format!(
            "at {:.1}s",
            d.as_secs_f64()
        )),
        first.as_secs_f64(),
    );
    Outcome {
        renewed_before,
        revoked_after,
        resumed_after: first,
    }
}

#[test]
fn a_zone_lost_to_timeouts_has_its_writer_revoked_before_the_lease_expires() {
    let on = lose_zone_silently(true);
    let revoked = on.revoked_after.expect("the verdict revoked the writer");
    // Two missed renewals: two thirds of 60 s after the last renewal, plus
    // the skew margin, a round and the view refresh; well before expiry.
    let expiry = Duration::from_secs(60).saturating_sub(on.renewed_before);
    assert!(revoked < expiry, "revoked {revoked:?}, expiry {expiry:?}");
    // Not pinned: when writes come back. A write sent to the lost writer on
    // an open connection waits the forward timeout (30 s), so the client
    // sees them back up to 30 s after the revoke.
    assert!(on.resumed_after > revoked);
}

#[test]
fn a_zone_lost_to_timeouts_waits_out_the_lease_without_verdicts() {
    let off = lose_zone_silently(false);
    let expiry = Duration::from_secs(60).saturating_sub(off.renewed_before);
    assert!(
        off.revoked_after
            .is_none_or(|at| at + Duration::from_secs(1) >= expiry),
        "revoked {:?} before expiry {expiry:?}",
        off.revoked_after
    );
    assert!(
        off.resumed_after + Duration::from_secs(1) >= expiry,
        "resumed {:?} before expiry {expiry:?}",
        off.resumed_after
    );
}
