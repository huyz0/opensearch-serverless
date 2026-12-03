//! Shared by the hedged-GET benches: a store behind a seeded latency with a
//! slow tail, and the measurement loop.

// ARITH: sizes and counts here are small bench constants.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::print_stdout,
    clippy::cast_precision_loss,
    dead_code
)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_blob::hedge_get::{GetHedge, HedgedGets};
use oss_blob::{
    BlobError, BlobStore, ByteRange, ChunkSink, ChunkSource, CreateOutcome, GetOutcome, ListPage,
    Meter, ObjectMeta, RegisterRead, S3Op, SwapOutcome,
};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};

pub const OBJECT: usize = 4 << 20;
pub const RANGE: u64 = 64 << 10;
pub const GETS: usize = 3_000;
pub const THREADS: usize = 8;
pub const BASE_MS: u64 = 20;
pub const JITTER_MS: u64 = 10;
pub const TAIL_MS: u64 = 250;

/// The emulator behind a seeded latency with a slow tail: the n-th GET gets
/// the same delay in every run, whatever else happens.
pub struct Slow<S> {
    pub inner: S,
    pub next: AtomicU64,
    pub tail_per_mille: u64,
}

pub fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

impl<S: BlobStore> BlobStore for Slow<S> {
    fn meter(&self) -> &Meter {
        self.inner.meter()
    }
    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> Result<GetOutcome, BlobError> {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let r = mix(n);
        let mut ms = BASE_MS + r % JITTER_MS;
        if (r >> 20) % 1000 < self.tail_per_mille {
            ms = TAIL_MS;
        }
        std::thread::sleep(Duration::from_millis(ms));
        self.inner.get(key, range, buf, sink)
    }
    fn put(&self, key: &str, body: &mut dyn ChunkSource, buf: &mut [u8]) -> Result<(), BlobError> {
        self.inner.put(key, body, buf)
    }
    fn create_if_absent(
        &self,
        key: &str,
        body: &mut dyn ChunkSource,
        buf: &mut [u8],
    ) -> Result<CreateOutcome, BlobError> {
        self.inner.create_if_absent(key, body, buf)
    }
    fn head(&self, key: &str) -> Result<Option<ObjectMeta>, BlobError> {
        self.inner.head(key)
    }
    fn delete(&self, key: &str) -> Result<(), BlobError> {
        self.inner.delete(key)
    }
    // LIST: forwards the trait's one listing; a bench never lists.
    fn list_prefix(
        &self,
        prefix: &str,
        start_after: Option<&str>,
        max_keys: usize,
        visit: &mut dyn FnMut(&str, u64),
    ) -> Result<ListPage, BlobError> {
        // LIST: the caller's one page, passed through.
        self.inner.list_prefix(prefix, start_after, max_keys, visit)
    }
    fn read_register(&self, key: &str, buf: &mut [u8]) -> Result<Option<RegisterRead>, BlobError> {
        self.inner.read_register(key, buf)
    }
    fn swap_register(
        &self,
        key: &str,
        expected: u64,
        value: &[u8],
    ) -> Result<SwapOutcome, BlobError> {
        self.inner.swap_register(key, expected, value)
    }
    fn create_register(&self, key: &str, value: &[u8]) -> Result<SwapOutcome, BlobError> {
        self.inner.create_register(key, value)
    }
    fn delete_register(&self, key: &str, expected: u64) -> Result<bool, BlobError> {
        self.inner.delete_register(key, expected)
    }
}

/// The process's CPU time so far, from `/proc/self/stat` (user + system).
#[allow(clippy::disallowed_methods)] // a few hundred bytes of /proc
pub fn cpu() -> Duration {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let after = stat.rsplit(')').next().unwrap_or("");
    let f: Vec<&str> = after.split_whitespace().collect();
    let ticks = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
    // utime and stime are fields 14 and 15; `after` starts at field 3.
    Duration::from_millis((ticks(11) + ticks(12)) * 10)
}

pub fn pct(sorted: &[Duration], p: f64) -> f64 {
    let at = ((sorted.len() as f64 * p).ceil() as usize).clamp(1, sorted.len()) - 1;
    sorted.get(at).copied().unwrap_or_default().as_secs_f64() * 1000.0
}

pub struct Run {
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub p999: f64,
    pub gets: u64,
    pub cpu_ms: f64,
    pub sent: u64,
    pub won: u64,
}

pub fn run<S: BlobStore + 'static>(slow: Arc<Slow<S>>, enabled: bool) -> Run {
    let data: Vec<u8> = (0..OBJECT).map(|i| (i % 253) as u8).collect();
    let config = BudgetConfig::new(1 << 28)
        .with_pool(Pool::Transport, 64 << 20)
        .expect("fits");
    let hedge = Arc::new(GetHedge::new());
    let settings = BTreeMap::from([
        (
            "serverless.store.get_hedge.enabled".to_owned(),
            enabled.to_string(),
        ),
        (
            "serverless.store.get_hedge.after_millis".to_owned(),
            "50".to_owned(),
        ),
    ]);
    hedge.apply(&settings).expect("valid");
    let store = Arc::new(HedgedGets::new(
        Arc::clone(&slow),
        Arc::clone(&hedge),
        MemoryBudget::new(&config),
    ));
    let took = Arc::new(Mutex::new(Vec::with_capacity(GETS)));
    let before = cpu();
    std::thread::scope(|scope| {
        for t in 0..THREADS {
            let (store, took, data) = (Arc::clone(&store), Arc::clone(&took), &data);
            scope.spawn(move || {
                let mut buf = vec![0u8; 16 << 10];
                for i in 0..GETS / THREADS {
                    let at = mix((t * 1_000_003 + i) as u64) % (OBJECT as u64 - RANGE);
                    let started = Instant::now();
                    let mut got = Vec::with_capacity(RANGE as usize);
                    store
                        .get(
                            "o",
                            ByteRange::From {
                                start: at,
                                len: RANGE,
                            },
                            &mut buf,
                            &mut |c: &[u8]| {
                                got.extend_from_slice(c);
                                Ok(())
                            },
                        )
                        .expect("reads");
                    let elapsed = started.elapsed();
                    let at = at as usize;
                    assert_eq!(got, data[at..at + RANGE as usize], "bytes match");
                    took.lock().unwrap().push(elapsed);
                }
            });
        }
    });
    let cpu_ms = (cpu() - before).as_secs_f64() * 1000.0;
    let mut took = took.lock().unwrap().clone();
    took.sort_unstable();
    // Let the losers finish counting.
    std::thread::sleep(Duration::from_millis(TAIL_MS + 100));
    let stats = hedge.stats();
    Run {
        p50: pct(&took, 0.50),
        p95: pct(&took, 0.95),
        p99: pct(&took, 0.99),
        p999: pct(&took, 0.999),
        gets: slow.meter().count(S3Op::GetRange),
        cpu_ms,
        sent: stats.sent,
        won: stats.won,
    }
}

/// Prints one regime, off against on.
pub fn report(label: &str, off: &Run, on: &Run) {
    println!("{label}:");
    for (name, r) in [("off", off), ("on ", on)] {
        println!(
            "  {name} p50 {:6.1} p95 {:6.1} p99 {:6.1} p99.9 {:6.1} ms  GETs {}  hedges sent {} won {}  cpu {:.0} ms",
            r.p50, r.p95, r.p99, r.p999, r.gets, r.sent, r.won, r.cpu_ms
        );
    }
    let extra = on.gets as f64 / off.gets as f64 - 1.0;
    println!(
        "  extra GETs {:.1}%, p99 {:.1} -> {:.1} ms",
        extra * 100.0,
        off.p99,
        on.p99
    );
}
