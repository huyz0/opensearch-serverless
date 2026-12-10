//! The probes of the refresh-gate measurement: a JSON number, percentiles,
//! this process's CPU, and the acknowledgements the writers saw.

pub mod cells;

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// The number after `"<field>":` following `after` in `text`, if any.
pub fn number(text: &str, after: &str, field: &str) -> Option<u64> {
    let rest = &text[text.find(after)?..];
    let key = format!("\"{field}\":");
    let f = rest.find(&key)?;
    rest[f + key.len()..]
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()
}

/// The `p`th percentile of `sorted`, zero for none.
pub fn percentile(sorted: &[Duration], p: usize) -> Duration {
    if sorted.is_empty() {
        return Duration::ZERO;
    }
    let at = (sorted.len() * p / 100).min(sorted.len() - 1);
    sorted[at]
}

/// `d` in milliseconds.
pub fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// This process's CPU seconds, user and system, from `/proc/self/stat`
/// (clock ticks of 1/100 s).
pub fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = stat.rsplit_once(')').map_or("", |(_, rest)| rest);
    let fields: Vec<&str> = after.split_whitespace().collect();
    let tick = |i: usize| {
        fields
            .get(i)
            .and_then(|v| v.parse::<f64>().ok())
            .unwrap_or(0.0)
    };
    // utime and stime are fields 14 and 15; `after` starts at field 3.
    (tick(11) + tick(12)) / 100.0
}

/// What the writers have had acknowledged: the running count, and when
/// each count was reached, in order of acknowledgement.
#[derive(Default)]
pub struct Acks {
    log: Mutex<Vec<(u64, Instant)>>,
    /// Records acknowledged so far.
    pub total: AtomicU64,
}

impl Acks {
    /// `n` more records acknowledged now.
    pub fn acked(&self, n: u64) {
        let mut log = self.log.lock().unwrap();
        let total = self.total.fetch_add(n, Ordering::SeqCst) + n;
        log.push((total, Instant::now()));
    }

    /// The latest count and when it was reached.
    pub fn latest(&self) -> Option<(u64, Instant)> {
        self.log.lock().unwrap().last().copied()
    }

    /// When the `n`th acknowledged record (from 1) was acknowledged.
    pub fn when(&self, n: u64) -> Option<Instant> {
        let log = self.log.lock().unwrap();
        let at = log.partition_point(|(total, _)| *total < n);
        log.get(at).map(|(_, when)| *when)
    }
}
