//! docs/specs/zone-loss-takeover/SPEC.md: an object store outage under an
//! `ebs` index with the lease heartbeat off and on. Six nodes in three zones
//! over the S3 emulator with latency, 60 s leases, copy confirmations and the
//! quorum write log on; a probe writes a document every 250 ms and refreshes
//! every 2 s while the store answers every request unavailable for a while,
//! then comes back. Printed (provisional: one sandbox): writes and refreshes
//! acknowledged before, during and after the outage, when each came back,
//! and the holders' `not_valid` refusals (a holder whose own lease it no
//! longer holds good). Run by hand: `cargo test -p oss-node --all-features
//! --test ebs_outage_measure -- --ignored --nocapture`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

mod suite_rig;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use suite_rig::{Cluster, wait_for};

/// Lease lifetime: the default, so the self-fence's margins are the real ones.
const TTL_MS: u64 = 60_000;

/// The nodes and their zones.
const NODES: [(&str, &str); 6] = [
    ("n1", "a"),
    ("n2", "b"),
    ("n3", "c"),
    ("n4", "a"),
    ("n5", "b"),
    ("n6", "c"),
];

/// How long the probe runs before the outage and after the store is back.
const BEFORE: Duration = Duration::from_secs(20);
const AFTER: Duration = Duration::from_secs(60);

fn fleet(dir: &std::path::Path, on: bool) -> Cluster {
    let mut cluster = Cluster::new(TTL_MS, 1, false).expect("the emulator");
    for (key, value) in [
        (
            "serverless.lease.heartbeat",
            if on { "verdict" } else { "off" },
        ),
        (
            "serverless.lease.heartbeat.zone_verdict",
            if on { "true" } else { "false" },
        ),
        ("cluster.routing.allocation.disk.threshold_enabled", "false"),
        ("cluster.routing.allocation.awareness.attributes", "zone"),
        ("serverless.copies.holder.enabled", "true"),
        ("serverless.copies.confirm_timeout_millis", "2000"),
        ("serverless.storage.ebs.enabled", "true"),
        ("serverless.search.refresh_visibility", "owner"),
        ("serverless.wal.node_log.quorum.enabled", "true"),
        ("serverless.wal.node_log.quorum.replica.enabled", "true"),
        ("serverless.wal.node_log.quorum.ack_timeout_millis", "1000"),
    ] {
        cluster.put_setting(key, value);
    }
    // What a node reads from the register once at start, the rig answers
    // from its own variables (as a booted node's `persisted::node_config`).
    for (key, value) in [
        ("cluster.routing.allocation.awareness.attributes", "zone"),
        ("serverless.wal.node_log.quorum.replica.enabled", "true"),
        ("serverless.wal.node_log.quorum.enabled", "true"),
    ] {
        cluster.set(key, value);
    }
    for (id, zone) in NODES {
        let copies = dir.join(id);
        cluster.set("OSS_LOCAL_COPY_DIR", &copies.display().to_string());
        cluster.set("OSS_LOCAL_COPY_BYTES", "268435456");
        cluster.set("OSS_LOCAL_COPY_MAX_EXTENTS", "10000");
        cluster.set("OSS_NODE_ATTR_ZONE", zone);
        cluster.add(id);
    }
    wait_for("every node sees six", 90, || {
        (0..NODES.len()).all(|s| cluster.nodes_seen(s) == 6)
    });
    let body =
        r#"{"settings":{"index.serverless.storage.mode":"ebs","index.serverless.bucket":"off"}}"#;
    let mut last = String::new();
    let created = (0..300).any(|_| {
        let r = cluster.call(0, "PUT", "/kept", Some(body));
        last = format!("{} {}", r.status, r.text());
        std::thread::sleep(Duration::from_millis(200));
        r.status == 200
    });
    assert!(created, "the ebs index is not created: {last}");
    wait_for("a first write and refresh", 60, || {
        let put = cluster.call(0, "PUT", "/kept/_doc/first", Some(r#"{"n":0}"#));
        (200..300).contains(&put.status)
            && cluster
                .call(0, "POST", "/kept/_refresh", None)
                .text()
                .contains(r#""successful":1"#)
    });
    cluster
}

/// The holders' `not_valid` refusals summed over the fleet.
fn not_valid(cluster: &Cluster) -> u64 {
    (0..NODES.len())
        .map(|s| {
            let text = cluster
                .call(s, "GET", "/_nodes/_local/stats/serverless_copies", None)
                .text();
            text.match_indices(r#""not_valid":"#)
                .filter_map(|(at, key)| {
                    let rest = &text[at + key.len()..];
                    let end = rest.find(|c: char| !c.is_ascii_digit())?;
                    rest[..end].parse::<u64>().ok()
                })
                .sum::<u64>()
        })
        .sum()
}

/// When each call was sent, relative to the outage's start, and whether it
/// was acknowledged.
type Seen = Vec<(f64, bool)>;

/// The first refusals each probe saw after the store came back, for the
/// printout.
static AFTER_ANSWERS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

fn note_after(t: f64, down: f64, what: &str, status: u16, text: &str) {
    let mut seen = AFTER_ANSWERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    // The first two refusals during the outage and the first two after it.
    let phase = if t >= down { "after" } else { "during" };
    let tag = format!("{what} {phase}");
    if t >= 0.0 && seen.iter().filter(|s| s.starts_with(&tag)).count() < 2 {
        let text: String = text.chars().take(300).collect();
        seen.push(format!("{tag} at {t:.1}s: {status} {text}"));
    }
}

fn summary(name: &str, seen: &Seen, down: f64) {
    let count = |from: f64, to: f64| {
        let in_range: Vec<_> = seen.iter().filter(|(t, _)| *t >= from && *t < to).collect();
        let ok = in_range.iter().filter(|(_, ok)| *ok).count();
        format!("{ok}/{}", in_range.len())
    };
    let back = seen
        .iter()
        .find(|(t, ok)| *t >= down && *ok)
        .map_or("never".to_owned(), |(t, _)| format!("{:.1}s", t - down));
    let last = seen
        .iter()
        .filter(|(t, ok)| *t < down && *ok)
        .map(|(t, _)| *t)
        .fold(f64::NEG_INFINITY, f64::max);
    println!(
        "  {name}: before {}, during {}, after {}; last acknowledged during the outage at {:.1}s, first after it {back} after the store came back",
        count(f64::NEG_INFINITY, 0.0),
        count(0.0, down),
        count(down, f64::INFINITY),
        last,
    );
}

fn one_outage(on: bool, down: Duration) {
    let dir = oss_testkit::TempDir::new(&format!("ebs-outage-{on}"));
    let cluster = fleet(dir.path(), on);
    let refused_before = not_valid(&cluster);
    let stop = AtomicBool::new(false);
    let origin = Instant::now() + BEFORE;
    let at = |i: Instant| {
        if i >= origin {
            i.duration_since(origin).as_secs_f64()
        } else {
            -origin.duration_since(i).as_secs_f64()
        }
    };
    let (writes, refreshes, refused_at_end) = std::thread::scope(|scope| {
        let writing = scope.spawn(|| {
            let mut seen = Seen::new();
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let sent = Instant::now();
                let r = cluster.call(0, "PUT", &format!("/kept/_doc/p{n}"), Some(r#"{"n":1}"#));
                let ok = (200..300).contains(&r.status);
                if !ok {
                    note_after(at(sent), down.as_secs_f64(), "write", r.status, &r.text());
                }
                seen.push((at(sent), ok));
                n += 1;
                std::thread::sleep(Duration::from_millis(250));
            }
            seen
        });
        let refreshing = scope.spawn(|| {
            let mut seen = Seen::new();
            while !stop.load(Ordering::Relaxed) {
                let sent = Instant::now();
                let r = cluster.call(0, "POST", "/kept/_refresh", None);
                let ok = r.text().contains(r#""successful":1"#);
                if !ok {
                    note_after(at(sent), down.as_secs_f64(), "refresh", r.status, &r.text());
                }
                seen.push((at(sent), ok));
                std::thread::sleep(Duration::from_secs(2));
            }
            seen
        });
        std::thread::sleep(BEFORE);
        cluster.set_store_down(true);
        std::thread::sleep(down);
        cluster.set_store_down(false);
        std::thread::sleep(AFTER);
        let refused = not_valid(&cluster);
        stop.store(true, Ordering::Relaxed);
        (
            writing.join().expect("writes"),
            refreshing.join().expect("refreshes"),
            refused,
        )
    });
    println!(
        "ebs store outage {} s, heartbeat {}:",
        down.as_secs(),
        if on { "on" } else { "off" }
    );
    summary("writes", &writes, down.as_secs_f64());
    summary("refreshes", &refreshes, down.as_secs_f64());
    println!(
        "  holders' not_valid refusals: {}",
        refused_at_end - refused_before
    );
    for line in AFTER_ANSWERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain(..)
    {
        println!("  {line}");
    }
}

#[test]
#[ignore = "a measurement: about eight minutes; run with --ignored --nocapture"]
fn measure_a_store_outage_under_an_ebs_index_with_the_heartbeat_off_and_on() {
    // `EBS_OUTAGE_ONE` runs only a 35 s outage with the heartbeat off.
    let one = std::env::var_os("EBS_OUTAGE_ONE").is_some();
    let downs: &[u64] = if one { &[35] } else { &[35, 50] };
    let modes: &[bool] = if one { &[false] } else { &[false, true] };
    for &down in downs {
        let down = Duration::from_secs(down);
        for &on in modes {
            one_outage(on, down);
        }
    }
}
