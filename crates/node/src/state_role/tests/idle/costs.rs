//! What a register write costs on a state group against the bucket
//! (`#[cfg(test)]`, ADR 0908 "Costs" table, docs/specs/metadata-on-state
//! AC-37): writers swap their own register in a loop, as a shard's commit
//! register or a node's lease would, and the test prints the latency
//! percentiles, the rate, the process CPU a write, and the replica bytes
//! and messages a write on the group; then how much memory the three
//! voters hold for each byte of registers. The group runs three replicas
//! in this process over the real signed transport, each on its own
//! directory with fsync; the bucket is the in-process emulator on the
//! Java shell's S3 profile (GET 20-30 ms, PUT 40-60 ms). Every number is
//! provisional. The measurements assert only that every write applied;
//! run them by hand, alone:
//! `cargo test --release -p oss-node --lib state_role::tests::idle::costs -- --ignored --nocapture --test-threads 1`.
//! One test runs always: a register write sends each follower its entry
//! once (docs/specs/ebs-state-role AC-56), counted on a group of its own.
// ARITH: test counts and sizes are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use oss_blob::emulator::Emulator;
use oss_blob::emulator::faults::Latency;
use oss_blob::register::SwapOutcome;
use oss_blob::state::BlobState;
use oss_blob::{BlobStore, S3Op};

use oss_state::Op;
use oss_state::command::Reply;
use oss_state::ranges::Groups;
use oss_state::wire::Request;

use super::*;

/// Sets the modelled hop while alive, and puts it back to none when
/// dropped, a failed measurement included.
struct Hop;

impl Hop {
    fn set(micros: u64) -> Self {
        HOP_MICROS.store(micros, Ordering::Relaxed);
        Self
    }
}

impl Drop for Hop {
    fn drop(&mut self) {
        HOP_MICROS.store(0, Ordering::Relaxed);
    }
}

// A commit register's manifest, and a node's lease.
const MANIFEST: usize = 5 * 1_024;
const LEASE: usize = 256;

/// What one run of writers measured.
struct Sample {
    sorted: Vec<Duration>,
    secs: f64,
    cpu: f64,
    replica_bytes: u64,
    messages: u64,
}

impl Sample {
    fn writes(&self) -> usize {
        self.sorted.len()
    }

    fn at(&self, per_mille: usize) -> f64 {
        let at = self.sorted.len().saturating_mul(per_mille) / 1_000;
        let d = self.sorted[at.min(self.sorted.len().saturating_sub(1))];
        d.as_secs_f64() * 1_000.0
    }

    fn print(&self, what: &str) {
        let n = self.writes() as f64;
        println!(
            "{what}: {} writes, p50 {:.2} ms, p99 {:.2} ms, p99.9 {:.2} ms, {:.0} writes/s, \
             CPU {:.0} us/write, replica {:.0} B/write in {:.2} messages/write",
            self.writes(),
            self.at(500),
            self.at(990),
            self.at(999),
            n / self.secs,
            self.cpu / n * 1e6,
            self.replica_bytes as f64 / n,
            self.messages as f64 / n,
        );
    }
}

// `writers` threads each create their own register under `prefix` and
// swap it `swaps` times with a `bytes` value, every write timed.
fn run(
    store: &(dyn StateStore + Sync),
    prefix: &str,
    bytes: usize,
    writers: usize,
    swaps: usize,
) -> Sample {
    // ALLOC: one value of a test size.
    let value = vec![7_u8; bytes];
    let (cpu, bytes_before, sent_before) =
        (cpu_secs(), REPLICA_BYTES.load(Ordering::Relaxed), sent());
    let started = Instant::now();
    let mut sorted: Vec<Duration> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..writers)
            .map(|w| {
                let value = &value;
                s.spawn(move || {
                    let key = format!("{prefix}/{w}");
                    let mut generation = match store.create(&key, value).expect("create") {
                        SwapOutcome::Applied(g) => g,
                        other => panic!("create of {key}: {other:?}"),
                    };
                    // ALLOC: one duration a write, at most a few thousand.
                    let mut times = Vec::with_capacity(swaps);
                    for _ in 0..swaps {
                        let at = Instant::now();
                        match store.swap(&key, generation, value).expect("swap") {
                            SwapOutcome::Applied(g) => generation = g,
                            other => panic!("swap of {key}: {other:?}"),
                        }
                        times.push(at.elapsed());
                    }
                    times
                })
            })
            .collect();
        handles
            .into_iter()
            .flat_map(|h| h.join().expect("writer"))
            .collect()
    });
    let secs = started.elapsed().as_secs_f64();
    sorted.sort_unstable();
    Sample {
        sorted,
        secs,
        cpu: cpu_secs() - cpu,
        replica_bytes: REPLICA_BYTES.load(Ordering::Relaxed) - bytes_before,
        messages: sent() - sent_before,
    }
}

// Three voters on the default host settings and clocks, holding up to
// 1 GiB of registers each.
fn group(tag: &str) -> Cluster {
    group_with(tag, Settings::default())
}

/// [`group`] on other host settings.
fn group_with(tag: &str, settings: Settings) -> Cluster {
    group_on(tag, settings, Timing::default().snapshots)
}

/// [`group_with`], its snapshots written by `snapshots` (none: by each
/// replica's driver).
fn group_on(tag: &str, settings: Settings, snapshots: Option<Arc<SnapshotPool>>) -> Cluster {
    group_own(tag, settings, (snapshots, 0))
}

/// [`group_on`], each voter with a pool of `own` writers of its own when
/// `own` is above 0.
fn group_own(
    tag: &str,
    settings: Settings,
    (snapshots, own_pool): (Option<Arc<SnapshotPool>>, usize),
) -> Cluster {
    let timing = Timing {
        tick: Duration::from_millis(100),
        election: 10,
        heartbeat: 2,
        snapshots,
        own_pool,
        ..Timing::default()
    };
    let cluster = Cluster::build(tag, settings, 0, 1 << 30, timing);
    cluster.wait("a leader", |c| c.leader().is_some());
    cluster
}

// The emulator on the Java shell's S3 profile.
fn bucket() -> BlobState {
    let emulator = Emulator::new(8 << 30, 9);
    let ms = Duration::from_millis;
    let get = Latency {
        base: ms(20),
        jitter: ms(10),
    };
    let put = Latency {
        base: ms(40),
        jitter: ms(20),
    };
    for op in [S3Op::Get, S3Op::GetRange, S3Op::Head] {
        emulator.set_latency(op, get);
    }
    emulator.set_latency(S3Op::Put, put);
    BlobState::new(Arc::new(emulator) as Arc<dyn BlobStore>)
}

/// The writer counts and swaps each measures: 300 to 640 writes a run.
const SHAPES: [(usize, usize); 3] = [(1, 300), (16, 30), (64, 10)];

#[test]
#[ignore = "measurement, run by hand"]
fn register_writes_on_a_group_against_the_bucket() {
    let cluster = group("costs-writes");
    let store = cluster.client();
    // Warm the client's leader and the transport's connections.
    let _ = run(&store, "warm", MANIFEST, 4, 20);
    for hop in [0_u64, 1_000] {
        let _hop = Hop::set(hop);
        for (bytes, name) in [(MANIFEST, "manifest"), (LEASE, "lease")] {
            for (writers, swaps) in SHAPES {
                let prefix = format!("g{hop}/{name}/{writers}");
                let sample = run(&store, &prefix, bytes, writers, swaps);
                assert_eq!(sample.writes(), writers * swaps);
                sample.print(&format!(
                    "group, hop {hop} us, {name} {bytes} B, {writers} writers"
                ));
            }
        }
    }
    let bucket = bucket();
    for (writers, swaps) in [(1, 200), (16, 50), (64, 20)] {
        let sample = run(&bucket, &format!("b/{writers}"), MANIFEST, writers, swaps);
        assert_eq!(sample.writes(), writers * swaps);
        sample.print(&format!("bucket, manifest {MANIFEST} B, {writers} writers"));
    }
}

// Resident memory of this process, in bytes: `VmRSS` of /proc/self/status.
fn rss() -> u64 {
    use std::io::BufRead;
    let status = std::fs::File::open("/proc/self/status").expect("status");
    let line = std::io::BufReader::new(status)
        .lines()
        .map_while(Result::ok)
        .find(|l| l.starts_with("VmRSS:"))
        .expect("VmRSS");
    let kib: u64 = line
        .split_whitespace()
        .nth(1)
        .and_then(|n| n.parse().ok())
        .expect("kib");
    kib * 1_024
}

/// Registers written for the memory measurement: 32,768 of 5 KiB, 160 MiB.
const HELD: usize = 32_768;
/// Entries between the memory measurement's snapshots: a log cut eight
/// times while it writes.
const SNAPSHOT_EVERY: u64 = 4_096;

#[test]
#[ignore = "measurement, run by hand"]
fn voter_memory_for_each_byte_of_registers() {
    let settings = Settings {
        snapshot_every: SNAPSHOT_EVERY,
        ..Settings::default()
    };
    let cluster = group_with("costs-memory", settings);
    let store = cluster.client();
    let _ = run(&store, "warm", MANIFEST, 4, 20);
    let before = rss();
    // ALLOC: one value of a test size.
    let value = vec![7_u8; MANIFEST];
    std::thread::scope(|s| {
        for w in 0..16 {
            let (store, value) = (&store, &value);
            s.spawn(move || {
                for i in (w..HELD).step_by(16) {
                    let outcome = store
                        .create(&format!("held/{i:06}"), value)
                        .expect("create");
                    assert!(matches!(outcome, SwapOutcome::Applied(_)), "{outcome:?}");
                }
            });
        }
    });
    let after = rss();
    let held = (HELD * MANIFEST) as f64;
    let grown = after.saturating_sub(before) as f64;
    println!(
        "memory: {:.0} MiB of registers, process grew {:.0} MiB, {:.2} B a voter for each register byte",
        held / 1_048_576.0,
        grown / 1_048_576.0,
        grown / 3.0 / held,
    );
    // Once every voter's snapshot covers what it applied, its log is cut.
    let compacted = Instant::now();
    cluster.wait("every voter compacted", |c| {
        (0..3).all(|i| {
            c.status(i)
                .is_some_and(|s| s.snapshot > 0 && s.applied - s.snapshot <= SNAPSHOT_EVERY)
        })
    });
    let cut = rss().saturating_sub(before) as f64;
    println!(
        "memory after compaction ({:?}): process grew {:.0} MiB, {:.2} B a voter for each register byte",
        compacted.elapsed(),
        cut / 1_048_576.0,
        cut / 3.0 / held,
    );
}

/// Swaps for the log memory measurement: 64 registers of 5 KiB swapped
/// 600 times each, 188 MiB of entries over 320 KiB of registers.
const SWAPPERS: usize = 64;
const SWAPS_EACH: usize = 600;

#[test]
#[ignore = "measurement, run by hand"]
fn voter_log_memory_under_swaps_by_log_bytes() {
    for log_bytes in [0, Settings::default().snapshot_log_bytes] {
        let settings = Settings {
            snapshot_log_bytes: log_bytes,
            ..Settings::default()
        };
        let cluster = group_with(&format!("costs-log-{log_bytes}"), settings);
        let store = cluster.client();
        let _ = run(&store, "warm", MANIFEST, 4, 20);
        let before = rss();
        let sample = run(&store, "swapped", MANIFEST, SWAPPERS, SWAPS_EACH);
        let grown = rss().saturating_sub(before) as f64;
        let status = cluster.status(0).expect("voter 0");
        println!(
            "log bytes {log_bytes}: process grew {:.0} MiB, {:.0} MiB a voter; voter 0 log {} entries; {:.0} swaps/s",
            grown / 1_048_576.0,
            grown / 3.0 / 1_048_576.0,
            status.applied - status.snapshot,
            sample.writes() as f64 / sample.secs,
        );
    }
}

/// The data groups the counting tests start: no other test uses these ids.
const ONE_BY_ONE: u64 = 4_242;
const AT_ONCE: u64 = 4_243;
/// The most calls a write takes on its own: two appends, their answers,
/// the commit's two appends and answers, the client's call, and room for
/// heartbeats.
const MOST_CALLS: u64 = 12;
/// The most calls a write takes among 16 writers at once, whose messages
/// share calls (3 measured).
const MOST_CALLS_BATCHED: u64 = 5;
const WRITERS: u64 = 16;
const SWAPS: u64 = 5;

// Creates `key` and swaps it `swaps` times with a 5 KiB value on `group`.
fn write(client: &super::super::NodeGroups, group: u64, key: &str, swaps: u64) {
    // ALLOC: one value of a test size.
    let value = vec![7_u8; MANIFEST];
    let create = Request::Op(Op::Create {
        key: key.to_owned(),
        value: value.clone(),
        rand: 1,
    });
    let Some(Reply::Swap(SwapOutcome::Applied(mut generation))) = client.exchange(group, &create)
    else {
        panic!("create {key}");
    };
    for rand in 0..swaps {
        let swap = Request::Op(Op::Swap {
            key: key.to_owned(),
            expected: generation,
            value: value.clone(),
            rand,
        });
        match client.exchange(group, &swap) {
            Some(Reply::Swap(SwapOutcome::Applied(g))) => generation = g,
            other => panic!("swap {key} {rand}: {other:?}"),
        }
    }
}

// Replica calls and their bytes sent for `group` so far.
fn counts(group: u64) -> (u64, u64) {
    BY_GROUP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&group)
        .copied()
        .unwrap_or((0, 0))
}

// Starts `group` on a three-node cluster, settles it with one write, runs
// `writes`, and answers the calls and bytes a write over `count` writes.
fn per_write(
    tag: &str,
    group: u64,
    count: u64,
    writes: impl FnOnce(&super::super::NodeGroups),
) -> (u64, u64) {
    let cluster = Cluster::new(tag, settings());
    let replicas: Vec<NodeId> = cluster.names.iter().map(|(id, _)| *id).collect();
    for m in &cluster.members {
        let starter = m.starter.as_ref().expect("starter");
        starter
            .start(group, &replicas, Some(&oss_state::Kv::new(1 << 20)))
            .expect("child");
    }
    let client = super::super::NodeGroups::new(
        cluster.names.clone(),
        link(&cluster.addresses, &identity("client", "ec")),
        ClientSettings {
            deadline: Duration::from_secs(30),
            attempt: Duration::from_secs(5),
            ..ClientSettings::default()
        },
    );
    write(&client, group, "settle", 1);
    let (calls, bytes) = counts(group);
    writes(&client);
    let (after, after_bytes) = counts(group);
    let per = ((after - calls) / count, (after_bytes - bytes) / count);
    eprintln!("{tag}: {} calls, {} bytes a write", per.0, per.1);
    per
}

#[test]
fn a_register_write_sends_each_follower_its_entry_once() {
    let (calls, bytes) = per_write("costs-one", ONE_BY_ONE, 50, |client| {
        write(client, ONE_BY_ONE, "commit", 49);
    });
    assert!(calls <= MOST_CALLS, "{calls} calls a write");
    let most = 3 * u64::try_from(MANIFEST).expect("size");
    assert!(bytes <= most, "{bytes} bytes a write");
}

#[test]
fn writes_at_once_share_calls_and_every_message_of_a_call_is_taken() {
    let (calls, bytes) = per_write("costs-at-once", AT_ONCE, WRITERS * (SWAPS + 1), |client| {
        std::thread::scope(|s| {
            for w in 0..WRITERS {
                s.spawn(move || write(client, AT_ONCE, &format!("commit/{w}"), SWAPS));
            }
        });
    });
    assert!(calls <= MOST_CALLS_BATCHED, "{calls} calls a write");
    let most = 3 * u64::try_from(MANIFEST).expect("size");
    assert!(bytes <= most, "{bytes} bytes a write");
}

#[path = "snapshot_stall.rs"]
mod snapshot_stall;

// The orphan sweeper is the writer's (oss-janitor).
#[cfg(feature = "writer")]
#[path = "orphan_cost.rs"]
mod orphan_cost;

#[path = "split_gain.rs"]
mod split_gain;
