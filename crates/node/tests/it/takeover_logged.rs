//! docs/specs/commit-cost-soak: staging, logging and opening from logged
//! commits at 1,000 packed shards, against packs alone. Evidence run by hand:
//! `cargo test -p oss-node --features writer --release --test it takeover_logged::
//! -- --ignored --nocapture`.

// ARITH: test arithmetic on counts and durations; an overflow panics the test.
// The process CPU time is read whole from /proc, a few hundred bytes.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]
#![cfg(feature = "writer")]

use crate::proactive_support;

use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::time::{Duration, Instant};

use oss_blob::S3Op;
use oss_blob::emulator::faults::Latency;
use oss_cluster::SystemClock;
use oss_node::writer::{DescriptorIncarnation, Incarnation, PackConfig, ProactiveTakeover};
use proactive_support::*;

const SHARDS: u32 = 1_000;
const WIDTH: usize = 16;
/// Documents a shard gets four of on average, published in full.
const DOCS: u32 = 4_000;
const OPS: [S3Op; 5] = [S3Op::Get, S3Op::GetRange, S3Op::Head, S3Op::Put, S3Op::List];

fn packs() -> PackConfig {
    PackConfig {
        max_blob_bytes: 8 << 20,
        linger: Duration::from_millis(1),
        publish_threads: 8,
        collect: false,
    }
}

fn incarnation(c: &Cluster) -> (Arc<dyn Incarnation>, Duration) {
    (
        Arc::new(DescriptorIncarnation::new(Arc::clone(&c.descriptors))),
        Duration::from_secs(600),
    )
}

/// The process's user and system CPU time, from `/proc/self/stat` (clock
/// ticks of 10 ms).
fn cpu() -> Duration {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("stat");
    let fields: Vec<&str> = stat
        .rsplit_once(')')
        .expect("comm")
        .1
        .split_whitespace()
        .collect();
    let ticks: u64 =
        fields[11].parse::<u64>().expect("utime") + fields[12].parse::<u64>().expect("stime");
    Duration::from_millis(ticks * 10)
}

/// Requests by operation, in `OPS` order.
fn counts(c: &Cluster) -> Vec<u64> {
    OPS.iter().map(|op| c.base().meter().count(*op)).collect()
}

fn minus(now: &[u64], before: &[u64]) -> Vec<u64> {
    now.iter().zip(before).map(|(a, b)| a - b).collect()
}

/// The log window a node gathers writes in, as a booted node's default.
const WINDOW: Duration = Duration::from_millis(250);
/// Writers at once, so a window gathers many writes as a busy node's does.
const WRITERS: u32 = 64;

/// Writes `count` documents `{prefix}{n}` from `WRITERS` threads.
fn write_many(role: &oss_node::writer::WriterRole, prefix: &str, count: u32) {
    std::thread::scope(|s| {
        for w in 0..WRITERS {
            s.spawn(move || {
                let mut n = w;
                while n < count {
                    write_id(role, &format!("{prefix}{n}"));
                    n += WRITERS;
                }
            });
        }
    });
}

/// What one phase cost.
#[derive(Debug)]
struct Phase {
    requests: Vec<u64>,
    took: Duration,
    cpu: Duration,
}

fn phase(c: &Cluster, f: impl FnOnce()) -> Phase {
    let (before, cpu_before, start) = (counts(c), cpu(), Instant::now());
    f();
    Phase {
        took: start.elapsed(),
        cpu: cpu() - cpu_before,
        requests: minus(&counts(c), &before),
    }
}

/// A node holding `SHARDS` packed shards publishes every shard in full, takes
/// as many documents again and publishes them in a routine pass, twice (the
/// phase staging changes; the first pass of a node also pays what it pays
/// once), takes half as many more that stay in the log, dies, and a second
/// node takes every shard by the proactive pass.
fn run(commits: Commits) -> (Phase, Phase, Phase) {
    let c = cluster_of(4 << 30);
    create_n(&c, "logs", "u1", SHARDS);
    let one = node_with_commits(
        &c,
        "node-1",
        1,
        Arc::new(SystemClock),
        Box::new(|| 1_000),
        None,
        |routes| Arc::new(routes),
        incarnation(&c),
        Some(packs()),
        30_000,
        commits,
    );
    let info = info_n(SHARDS);
    write_many(&one.role, "p", DOCS);
    for shard in one.role.held_shards() {
        one.role.refresh(&info, shard.shard).expect("published");
    }
    write_many(&one.role, "r", DOCS);
    let first = phase(&c, || {
        one.role.publish_due();
    });
    write_many(&one.role, "s", DOCS);
    let routine = phase(&c, || {
        one.role.publish_due();
    });
    write_many(&one.role, "l", DOCS / 2);
    let calls = Arc::new(AtomicUsize::new(0));
    let take = takeover(&c, &one, &calls);
    let predecessors = Arc::clone(&take.predecessors);
    let two = node_with_commits(
        &c,
        "node-2",
        2,
        Arc::new(Later),
        Box::new(|| 1_000),
        Some(take),
        |routes| Arc::new(routes),
        incarnation(&c),
        Some(packs()),
        30_000,
        commits,
    );
    for op in OPS {
        c.store.set_latency(
            op,
            Latency {
                base: Duration::from_millis(20),
                jitter: Duration::from_millis(7),
            },
        );
    }
    let mut cfg = config(true);
    cfg.max_concurrent = WIDTH;
    cfg.pass = Duration::from_secs(3_600);
    let pass = ProactiveTakeover::new("node-2", cfg, Arc::clone(&two.role), predecessors);
    let mut report = None;
    let taken = phase(&c, || report = Some(pass.pass(&dead(&one))));
    let report = report.expect("a pass");
    for op in OPS {
        c.store.set_latency(op, Latency::default());
    }
    assert_eq!(report.taken, report.named, "{report:?}");
    assert!(report.taken >= 800, "{report:?}");
    for shard in &two.role.held_shards() {
        assert_eq!(
            two.role.max_seq_no(&shard.uuid, shard.shard),
            one.role.max_seq_no(&shard.uuid, shard.shard),
            "shard {} lost documents",
            shard.shard
        );
    }
    (first, routine, taken)
}

// docs/specs/commit-cost-soak: the 1,000-shard row.
#[test]
#[ignore = "evidence: run by hand with --release --nocapture"]
fn logged_commits_at_a_thousand_packed_shards_cost_against_packs_alone() {
    let packs = run(Commits {
        staging: None,
        logged: false,
        log_window: WINDOW,
    });
    let logged = run(Commits {
        staging: Some(Duration::from_secs(60)),
        logged: true,
        log_window: WINDOW,
    });
    for (label, (first, routine, taken)) in [("packs ", &packs), ("logged", &logged)] {
        for (what, p) in [
            ("first pass", first),
            ("next pass ", routine),
            ("takeover  ", taken),
        ] {
            eprintln!(
                "{label} {what}: {:?} (GET, range, HEAD, PUT, LIST) in {:?}, cpu {:?}",
                p.requests, p.took, p.cpu
            );
        }
    }
    // No LIST in either.
    for (first, routine, taken) in [&packs, &logged] {
        assert_eq!(
            first.requests[4] + routine.requests[4] + taken.requests[4],
            0
        );
    }
}
