//! docs/specs/blob-get-hedge AC-12: p99, extra GETs and CPU of hedged GETs
//! against an emulator behind a slow tail. Provisional; never real S3.
//!
//! `cargo test -p oss-blob --release --features emulator --test it hedge_get_bench:: -- --ignored --nocapture`

// ARITH: sizes and counts here are small bench constants.
#![allow(clippy::arithmetic_side_effects, clippy::print_stdout)]

use crate::hedge_bench;

use std::sync::Arc;
use std::sync::atomic::AtomicU64;

use hedge_bench::{BASE_MS, GETS, JITTER_MS, OBJECT, RANGE, Slow, TAIL_MS, THREADS, report, run};
use oss_blob::{BlobStore, Emulator, SliceSource};

fn slow(tail_per_mille: u64) -> Arc<Slow<Emulator>> {
    let slow = Arc::new(Slow {
        inner: Emulator::new(1 << 26, 1),
        next: AtomicU64::new(0),
        tail_per_mille,
    });
    let data: Vec<u8> = (0..OBJECT).map(|i| (i % 253) as u8).collect();
    slow.inner
        .put("o", &mut SliceSource::new(&data), &mut vec![0u8; 64 << 10])
        .expect("stored");
    slow
}

#[test]
#[ignore = "a measurement, run on request"]
fn hedged_gets_against_a_slow_tail() {
    println!(
        "{GETS} ranged GETs of {} KiB, {THREADS} threads, {BASE_MS}+{JITTER_MS} ms, tail {TAIL_MS} ms (provisional: emulator)",
        RANGE >> 10
    );
    for tail in [20u64, 100] {
        let off = run(slow(tail), false);
        let on = run(slow(tail), true);
        report(&format!("tail {}%", tail / 10), &off, &on);
        let extra = on.gets as f64 / off.gets as f64 - 1.0;
        // With a tail over 5% of requests the 95th percentile is the tail:
        // the delay rises to it and hedging has nothing to cut, by design.
        if tail <= 50 {
            assert!(on.p99 < off.p99, "hedging cuts p99");
        }
        assert!(extra <= 0.10, "extra GETs stay under 10%");
    }
}
