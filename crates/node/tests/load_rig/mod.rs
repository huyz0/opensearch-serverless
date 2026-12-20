//! Writers and searchers that run without a pause against a fleet while a
//! test counts turns of it: each turn's write and search latencies and the
//! requests not answered with a success.

// Each test file uses part of the rig.
#![allow(dead_code)]
// ARITH: test counts and durations are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A measurement prints what it saw.
#![allow(clippy::print_stdout)]

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::suite_rig::Reply;

/// The index the load writes and searches, with its six shards.
pub const INDEX: &str = r#"{"settings":{"index":{"number_of_shards":6}},"mappings":{"properties":{"n":{"type":"integer"},"t":{"type":"text"}}}}"#;

/// What a turn took: latencies, requests not answered with a success, and
/// the object-store reads the test adds (the emulator counts reads by key,
/// not PUTs).
#[derive(Default)]
pub struct Taken {
    pub writes: Vec<Duration>,
    pub searches: Vec<Duration>,
    pub failed: Vec<String>,
    pub reads: u64,
    pub members_reads: u64,
    pub counted: Duration,
}

impl Taken {
    /// Adds `other`'s counts to these.
    pub fn add(&mut self, other: Self) {
        self.writes.extend(other.writes);
        self.searches.extend(other.searches);
        self.failed.extend(other.failed);
        self.reads += other.reads;
        self.members_reads += other.members_reads;
        self.counted += other.counted;
    }

    /// Fails with the first few failures, or when nothing was answered.
    pub fn assert_answered(&self) {
        assert!(
            self.failed.is_empty(),
            "{:?}",
            &self.failed[..self.failed.len().min(3)]
        );
        assert!(!self.writes.is_empty() && !self.searches.is_empty());
    }
}

/// The `p`th percentile of `sorted` latencies.
pub fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let at = (sorted.len() * p / 100).min(sorted.len().saturating_sub(1));
    sorted.get(at).copied().unwrap_or_default()
}

/// Prints `t` as `name`'s line, latencies sorted.
pub fn report(name: &str, t: &mut Taken) {
    t.writes.sort();
    t.searches.sort();
    let minutes = t.counted.as_secs_f64() / 60.0;
    println!(
        "{name}: {} bulk writes p50 {:?} p99 {:?}; {} searches p50 {:?} p99 {:?}; \
         {:.0} reads a minute, {:.1} under cluster/members/",
        t.writes.len(),
        percentile(&t.writes, 50),
        percentile(&t.writes, 99),
        t.searches.len(),
        percentile(&t.searches, 50),
        percentile(&t.searches, 99),
        t.reads as f64 / minutes,
        t.members_reads as f64 / minutes,
    );
}

/// Sets its flag when dropped, on a panic too.
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// The running load, for the test to count turns of.
pub struct Load {
    taken: Mutex<Taken>,
    counting: AtomicBool,
}

impl Load {
    /// Counts the load for `turn`, then gives what it took.
    pub fn count(&self, turn: Duration) -> Taken {
        let started = Instant::now();
        self.counting.store(true, Ordering::Relaxed);
        std::thread::sleep(turn);
        self.counting.store(false, Ordering::Relaxed);
        let mut t = std::mem::take(&mut *self.taken.lock().unwrap());
        t.counted = started.elapsed();
        t
    }

    fn note(&self, took: Duration, ok: bool, write: bool, why: impl FnOnce() -> String) {
        if !self.counting.load(Ordering::Relaxed) {
            return;
        }
        let mut t = self.taken.lock().unwrap();
        match (ok, write) {
            (true, true) => t.writes.push(took),
            (true, false) => t.searches.push(took),
            (false, _) => t.failed.push(why()),
        }
    }
}

/// Runs `turns` while each of `writers` sends 10-document bulks to the
/// index `load` without a pause and each of `searchers` sends a match
/// query every 20 ms; stops them when `turns` ends or panics.
pub fn with_load<C, R>(writers: &[C], searchers: &[C], turns: impl FnOnce(&Load) -> R) -> R
where
    C: Fn(&str, &str, Option<&str>) -> Reply + Sync,
{
    let load = Load {
        taken: Mutex::new(Taken::default()),
        counting: AtomicBool::new(false),
    };
    let (stop, next) = (AtomicBool::new(false), AtomicUsize::new(0));
    std::thread::scope(|scope| {
        let _stop = StopOnDrop(&stop);
        for call in writers {
            let (load, stop, next) = (&load, &stop, &next);
            scope.spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    let mut body = String::new();
                    for _ in 0..10 {
                        let n = next.fetch_add(1, Ordering::Relaxed);
                        body.push_str(&format!(
                            "{{\"index\":{{\"_index\":\"load\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n},\"t\":\"word{} other\"}}\n",
                            n % 97
                        ));
                    }
                    let started = Instant::now();
                    let r = call("POST", "/_bulk", Some(&body));
                    let ok = r.status == 200 && r.text().contains("\"errors\":false");
                    load.note(started.elapsed(), ok, true, || {
                        format!("bulk {}: {}", r.status, r.text())
                    });
                }
            });
        }
        for call in searchers {
            let (load, stop) = (&load, &stop);
            scope.spawn(move || {
                let query = r#"{"query":{"match":{"t":"word7"}},"size":10}"#;
                while !stop.load(Ordering::Relaxed) {
                    let started = Instant::now();
                    let r = call("POST", "/load/_search", Some(query));
                    load.note(started.elapsed(), r.status == 200, false, || {
                        format!("search {}: {}", r.status, r.text())
                    });
                    std::thread::sleep(Duration::from_millis(20));
                }
            });
        }
        turns(&load)
    })
}
