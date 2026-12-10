//! docs/specs/tail-keep-pressure AC-7: the refresh-gate cells at 1,000
//! documents a second under visibility `everywhere`, with the pressure
//! switch off and on, run by hand (`cargo test --release -p oss-node
//! --all-features --test tail_keep_pressure_measure -- --ignored
//! --nocapture`; seconds a cell from `REFRESH_GATE_MEASURE_SECS`, default 30;
//! one cell by its row from `REFRESH_GATE_MEASURE_ONLY` (its partner not
//! run, so not interleaved), the cells from one on
//! from `REFRESH_GATE_MEASURE_FROM`, each cell `REFRESH_GATE_MEASURE_REPEAT`
//! times). Three nodes in two
//! zones over the S3 emulator behind its HTTP front end with the Java
//! shell's latency profile. Provisional: one sandbox, every node in one
//! process.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
#![allow(clippy::disallowed_methods)]
// A by-hand measurement: counts, rates and times in plain arithmetic.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

mod suite_rig;

#[path = "refresh_gate_rig/mod.rs"]
mod probe;

use std::time::Duration;

use probe::cells::{Cell, Figures, measure};
use probe::{ms, percentile};

fn print(cell: Cell, run: usize, f: &Figures) {
    let gate = if cell.gate == "enforce" {
        format!("{}/{}", f.short, f.busy)
    } else {
        "-".to_owned()
    };
    println!(
        "| {} | {} | {} | {} | {} B | {} | {:.0} | {:.0} / {:.0} | {} | {}/{}/{} | {} / {} | {} | {:.0} / {:.0} | {} / {} / {} | {} | {} | {} | {} | {:.2} / {:.2} | {} |",
        cell.gate,
        if cell.pressure { "on" } else { "off" },
        if cell.refreshes { "1/s" } else { "none" },
        cell.refresh_interval,
        cell.doc_bytes,
        run,
        f.rate,
        ms(percentile(&f.write, 50)),
        ms(percentile(&f.write, 99)),
        f.write_failed,
        f.fell_back,
        f.refresh_failed,
        f.refresh.len(),
        f.pressure_flushes,
        f.pressure_publishes,
        f.commits,
        ms(percentile(&f.visible, 50)),
        ms(percentile(&f.visible, 99)),
        f.visible.len(),
        f.visible_gave_up,
        f.visible_cut,
        f.refused,
        f.dropped,
        f.kept_records,
        gate,
        f.gets as f64 / f.elapsed,
        f.puts as f64 / f.elapsed,
        f.puts,
    );
}

#[test]
#[ignore = "measurement, run by hand"]
fn the_keep_under_pressure_with_the_switch_off_and_on() {
    let secs: u64 = std::env::var("REFRESH_GATE_MEASURE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    // `REFRESH_GATE_MEASURE_REPEAT` runs each cell that many times, its
    // off and on runs interleaved.
    let repeat: usize = std::env::var("REFRESH_GATE_MEASURE_REPEAT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let mut cells = Vec::new();
    // (gate, holder pace, client refreshes, refresh interval, document bytes)
    for (gate, pace, refreshes, interval, bytes) in [
        ("off", None, true, "1s", 200),
        ("enforce", None, true, "1s", 200),
        ("enforce", Some("256kb"), true, "1s", 200),
        ("off", None, false, "1s", 200),
        // No routine publish by age, and about 2 KB a record: the byte
        // bound presses (about 6,200 records) before the node's 10,000
        // operations make the shard due, so it has no staged commit.
        ("off", None, false, "-1", 2_000),
        // About 2 KB a record: three quarters of the byte bound (12 MiB,
        // about 6,200 records) presses before the records' (15,000).
        ("off", None, false, "1s", 2_000),
    ] {
        for pressure in [false, true] {
            cells.push(Cell {
                gate,
                visibility: "everywhere",
                docs_per_sec: 1000,
                pace,
                pressure,
                refreshes,
                refresh_interval: interval,
                doc_bytes: bytes,
            });
        }
    }
    println!(
        "seconds a cell: {secs}; latency: the Java shell profile (GET 20-30 ms, PUT 40-60 ms)"
    );
    println!(
        "| gate | pressure | client refreshes | refresh interval | doc | run | acked/s | write p50 / p99 ms from due | bulks failed | fell back / failed / refreshes | pressure flushes / publishes | register writes | visible p50 / p99 ms | visible samples / gave up / cut | samples refused | dropped | kept max records | short/busy | GETs / PUTs a second | PUTs |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    // `REFRESH_GATE_MEASURE_ONLY` runs one cell, by its row from 0, and
    // `REFRESH_GATE_MEASURE_FROM` the cells from one on.
    let row = |key: &str| {
        std::env::var(key)
            .ok()
            .and_then(|v| v.parse::<usize>().ok())
    };
    let (only, from) = (
        row("REFRESH_GATE_MEASURE_ONLY"),
        row("REFRESH_GATE_MEASURE_FROM"),
    );
    for pair in (0..cells.len()).step_by(2) {
        for run in 0..repeat {
            // Off first on even runs, on first on odd ones: drift lands on
            // both sides.
            let order = if run % 2 == 0 {
                [pair, pair + 1]
            } else {
                [pair + 1, pair]
            };
            for i in order {
                if only.is_some_and(|o| o != i) || from.is_some_and(|f| i < f) {
                    continue;
                }
                let name = format!("tail-keep-pressure-measure-r{run}");
                let figures = measure(i, &name, cells[i], secs);
                print(cells[i], run, &figures);
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}
