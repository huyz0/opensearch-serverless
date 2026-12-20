//! docs/specs/zone-loss-takeover Z32: when the holders of an `ebs` shard stop
//! confirming copies during an object store outage, heartbeat verdicts off
//! and on. Six nodes in three zones over the S3 emulator, copy confirmation
//! and the quorum write log on, one `ebs` index; the store answers every
//! request unavailable for longer than a lease lifetime, then comes back.
//!
//! A probe asks each holder of the shard, over signed transport, to confirm
//! a copy of generation 0 over a base no writer's term reaches: a holder
//! whose own lease it holds good refuses it `stale` or `need_whole` before
//! copying anything, one that does not refuses it `not_valid`, so the probe
//! reads the holder's self-fence and keeps nothing. Under `verdict` a
//! holder stops at its last landed renewal plus two thirds of the lifetime
//! less the skew margin (Z17); with the heartbeat off, at its expiry less
//! the margin.
//!
//! The test runs with 15 s leases. The measurement runs the default 60 s:
//! `cargo test -p oss-node --all-features --test ebs_store_outage_boot --
//! --ignored --nocapture` (provisional: one sandbox).

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator", unix))]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

mod suite_rig;

#[path = "store_outage_probe/mod.rs"]
mod probe;

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use probe::{Answer, OTHERS, Prober, now_millis};
use suite_rig::{Cluster, wait_for};

/// The nodes and their zones.
const NODES: [(&str, &str); 6] = [
    ("n1", "a"),
    ("n2", "b"),
    ("n3", "c"),
    ("n4", "a"),
    ("n5", "b"),
    ("n6", "c"),
];

/// How often the probe asks each holder.
const PROBE_EVERY: Duration = Duration::from_millis(200);

/// The slack a self-fence time is held to: the probe's period, a
/// renewal's PUT latency and a busy sandbox.
const SLACK_MS: i64 = 1_500;

fn fleet(dir: &std::path::Path, ttl_ms: u64, on: bool) -> Cluster {
    let mut cluster = Cluster::new(ttl_ms, 1, false).expect("the emulator");
    let ttl = ttl_ms.to_string();
    for (key, value) in [
        // A measurement of either mode sets it: `verdict` is the default.
        (
            "serverless.lease.heartbeat",
            if on { "verdict" } else { "off" },
        ),
        (
            "serverless.lease.heartbeat.zone_verdict",
            if on { "true" } else { "false" },
        ),
        ("serverless.lease.ttl_millis", ttl.as_str()),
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
    // A few published commits, so every holder keeps a set above
    // generation 0.
    for n in 0..3 {
        wait_for("a write and a refresh", 60, || {
            let put = cluster.call(0, "PUT", &format!("/kept/_doc/d{n}"), Some(r#"{"n":0}"#));
            (200..300).contains(&put.status)
                && cluster
                    .call(0, "POST", "/kept/_refresh", None)
                    .text()
                    .contains(r#""successful":1"#)
        });
    }
    cluster
}

/// The `kept` index's uuid, from its settings.
fn index_uuid(cluster: &Cluster) -> String {
    let text = cluster.call(0, "GET", "/kept/_settings", None).text();
    let (_, rest) = text
        .split_once(r#""uuid":""#)
        .expect("the settings name the uuid");
    rest.split('"').next().expect("a closing quote").to_owned()
}

/// Node `id`'s lease as stored: its last landed renewal (expiry less the
/// lifetime it stamped), the lifetime, and whether it says it answers
/// heartbeats.
fn lease(cluster: &Cluster, id: &str) -> (i64, i64, bool) {
    let key = oss_format::lease_key("", id).expect("a key");
    let text = cluster.register_text(&key).expect("the lease");
    let lease = oss_format::NodeLease::parse(text.as_bytes()).expect("a lease");
    let lifetime = lease.lifetime_millis.expect("the lease says its lifetime");
    let heartbeat = lease
        .roles()
        .iter()
        .any(|r| r == oss_cluster::lease::heartbeat::HEARTBEAT_ROLE);
    (lease.expires_at_millis - lifetime, lifetime, heartbeat)
}

/// Whether node `id`'s holdings record names `shard`: one GET, of the
/// chunk the shard's name falls in.
fn holds(cluster: &Cluster, id: &str, shard: &str) -> bool {
    let chunk = oss_cluster::holdings::chunk_of(shard);
    let key = oss_format::holdings_chunk_key("", id, chunk).expect("a key");
    cluster.register_text(&key).is_some_and(|text| {
        oss_format::decode_holdings_chunk(text.as_bytes())
            .expect("a chunk")
            .shards
            .iter()
            .any(|line| oss_format::holding_key(line) == shard)
    })
}

/// What one holder answered through an outage, times in epoch milliseconds.
#[derive(Debug)]
struct Seen {
    id: &'static str,
    /// Its last renewal that landed before the outage, from its lease.
    renewed: i64,
    /// The first `not_valid` after the outage began.
    fenced: Option<i64>,
    /// The last good answer before `fenced`.
    last_good: Option<i64>,
    /// The first good answer after the store came back.
    back: Option<i64>,
    /// Answers neither good nor `not_valid`.
    other: usize,
}

/// One fleet through one outage: what each holder of the shard answered.
struct Outage {
    ttl: i64,
    on: bool,
    down_at: i64,
    up_at: i64,
    holders: Vec<Seen>,
}

fn run(ttl_ms: u64, on: bool, down: Duration, after: Duration) -> Outage {
    let dir = oss_testkit::TempDir::new(&format!("ebs-store-outage-{on}"));
    let booting = Instant::now();
    let cluster = fleet(dir.path(), ttl_ms, on);
    println!(
        "fleet up and written in {:.1} s",
        booting.elapsed().as_secs_f64()
    );
    let uuid = index_uuid(&cluster);
    let shard = format!("{uuid}/0");
    let mut slots = Vec::new();
    wait_for("two holders keep the shard", 60, || {
        slots = (0..NODES.len())
            .filter(|s| holds(&cluster, NODES[*s].0, &shard))
            .collect();
        slots.len() >= 2
    });
    println!(
        "holders recorded {:.1} s after the start",
        booting.elapsed().as_secs_f64()
    );
    let prober = Prober::new(cluster.store(), uuid);
    for &s in &slots {
        assert_eq!(
            prober.ask(cluster.node(s)),
            Answer::Good,
            "holder {} holds its lease good before the outage",
            NODES[s].0
        );
    }
    // Every lease says the mode the fleet runs (a renewal carries the role
    // once the node took the setting).
    wait_for("the leases say the heartbeat mode", 60, || {
        slots.iter().all(|s| lease(&cluster, NODES[*s].0).2 == on)
    });
    // The store goes down at least a second before any holder's next
    // renewal is due, so the renewal read is the last that lands.
    let mut renewed = Vec::new();
    wait_for("a second clear of every holder's next renewal", 60, || {
        renewed = slots
            .iter()
            .map(|s| lease(&cluster, NODES[*s].0).0)
            .collect();
        let next =
            renewed.iter().min().expect("holders") + i64::try_from(ttl_ms / 3).expect("fits");
        now_millis() + 1_000 < next
    });
    println!(
        "holders ready {:.1} s after the start",
        booting.elapsed().as_secs_f64()
    );
    let down_at = now_millis();
    cluster.set_store_down(true);
    let stop = AtomicBool::new(false);
    let up_at = std::sync::atomic::AtomicI64::new(i64::MAX);
    let answers = std::thread::scope(|scope| {
        let probing = scope.spawn(|| {
            let mut answers: Vec<Vec<(i64, Answer)>> = vec![Vec::new(); slots.len()];
            while !stop.load(Ordering::Relaxed) {
                for (i, &s) in slots.iter().enumerate() {
                    answers[i].push((now_millis(), prober.ask(cluster.node(s))));
                }
                std::thread::sleep(PROBE_EVERY);
            }
            answers
        });
        std::thread::sleep(down);
        up_at.store(now_millis(), Ordering::Relaxed);
        cluster.set_store_down(false);
        std::thread::sleep(after);
        stop.store(true, Ordering::Relaxed);
        probing.join().expect("the probe")
    });
    let up_at = up_at.load(Ordering::Relaxed);
    for line in OTHERS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain(..)
    {
        println!("  other answer: {line}");
    }
    let holders = slots
        .iter()
        .zip(answers)
        .zip(renewed)
        .map(|((&s, seen), renewed)| {
            let fenced = seen
                .iter()
                .find(|(t, a)| *t < up_at && *a == Answer::Fenced)
                .map(|(t, _)| *t);
            Seen {
                id: NODES[s].0,
                renewed,
                fenced,
                last_good: seen
                    .iter()
                    .filter(|(t, a)| *a == Answer::Good && fenced.is_none_or(|f| *t < f))
                    .filter(|(t, _)| *t < up_at)
                    .map(|(t, _)| *t)
                    .max(),
                back: seen
                    .iter()
                    .find(|(t, a)| *t >= up_at && *a == Answer::Good)
                    .map(|(t, _)| *t),
                other: seen.iter().filter(|(_, a)| *a == Answer::Other).count(),
            }
        })
        .collect();
    Outage {
        ttl: i64::try_from(ttl_ms).expect("fits"),
        on,
        down_at,
        up_at,
        holders,
    }
}

impl Outage {
    /// When a holder stops holding its lease good, after its last renewal:
    /// two thirds of the lifetime under `verdict`, the whole lifetime
    /// otherwise, less the skew margin either way.
    fn fence_after(&self) -> i64 {
        let skew = self.ttl / oss_cluster::lease::SKEW_MARGIN_DIVISOR;
        if self.on {
            self.ttl * 2 / 3 - skew
        } else {
            self.ttl - skew
        }
    }

    fn print(&self) {
        let secs = |ms: i64| ms as f64 / 1000.0;
        println!(
            "store outage {:.1} s, {} s leases, heartbeat {}: fence expected {:.1} s after the last renewal",
            secs(self.up_at - self.down_at),
            self.ttl / 1000,
            if self.on { "verdict" } else { "off" },
            secs(self.fence_after()),
        );
        for h in &self.holders {
            let at = |t: Option<i64>, from: i64| {
                t.map_or("never".to_owned(), |t| format!("{:.1} s", secs(t - from)))
            };
            println!(
                "  {}: last renewal {:.1} s before the outage; not_valid from {} after the outage began ({} after the renewal; last good {} after the renewal); good again {} after the store came back; other answers {}",
                h.id,
                secs(self.down_at - h.renewed),
                at(h.fenced, self.down_at),
                at(h.fenced, h.renewed),
                at(h.last_good, h.renewed),
                at(h.back, self.up_at),
                h.other,
            );
        }
    }

    /// Each holder held its lease good until its fence time after its
    /// last renewal and stopped there, give or take the slack, and
    /// confirmed again once the store was back.
    fn check(&self) {
        for h in &self.holders {
            let fenced = h
                .fenced
                .unwrap_or_else(|| panic!("{} never refused not_valid", h.id));
            assert!(
                fenced >= h.renewed + self.fence_after() - SLACK_MS,
                "{} stopped {} ms after its renewal, before {} ms",
                h.id,
                fenced - h.renewed,
                self.fence_after()
            );
            assert!(
                fenced <= h.renewed + self.fence_after() + SLACK_MS,
                "{} stopped {} ms after its renewal, past {} ms",
                h.id,
                fenced - h.renewed,
                self.fence_after()
            );
            assert_eq!(h.other, 0, "{} answered neither good nor not_valid", h.id);
            let back = h
                .back
                .unwrap_or_else(|| panic!("{} never confirmed again", h.id));
            assert!(
                back - self.up_at <= self.ttl,
                "{} confirmed again {} ms after the store came back",
                h.id,
                back - self.up_at
            );
        }
    }
}

#[test]
fn a_holder_stops_confirming_two_renewals_after_its_last_under_verdict_and_at_expiry_off() {
    // 15 s leases: verdict fences at 9.5 s after the last renewal, off at
    // 14.5 s; the outage outlasts both.
    let ttl = 15_000;
    let on = run(ttl, true, Duration::from_secs(17), Duration::from_secs(12));
    on.print();
    on.check();
    let off = run(ttl, false, Duration::from_secs(17), Duration::from_secs(12));
    off.print();
    off.check();
}

#[test]
#[ignore = "a measurement: about six minutes; run with --ignored --nocapture"]
fn measure_when_holders_stop_confirming_in_a_store_outage_with_60_s_leases() {
    for on in [true, false] {
        let outage = run(60_000, on, Duration::from_secs(65), Duration::from_secs(60));
        outage.print();
    }
}
