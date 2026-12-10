//! docs/specs/ebs-refresh-gate AC-5: refresh, visibility and keep figures
//! for each copy-gate mode and refresh visibility at three write rates, run
//! by hand (`cargo test --release -p oss-node --all-features --test
//! ebs_refresh_gate_measure -- --ignored --nocapture`; seconds a cell from
//! `REFRESH_GATE_MEASURE_SECS`, default 30). Three nodes in two zones over
//! the S3 emulator behind its HTTP front end with the Java shell's latency
//! profile. Provisional: one sandbox, every node in one process.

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

use probe::cells::{Cell, Figures, measure};
use probe::{ms, percentile};

fn print(cell: Cell, f: &Figures) {
    let per = |n: u64| {
        if f.commits == 0 {
            "-".to_owned()
        } else {
            format!("{:.1}", n as f64 / f.commits as f64)
        }
    };
    let gate = f.gate_millis.map_or_else(
        || "-".to_owned(),
        |(millis, commits)| format!("{:.0}", millis as f64 / commits as f64),
    );
    println!(
        "| {} | {} | {}{} | {:.0} | {:.0} / {:.0} | {}/{}/{} | {:.0} / {:.0} | {:.0} / {:.0} | {} / {} KiB | {} | {} | {} | {}/{} | {} / {} | {:.1} / {:.1} | {:.1} |",
        cell.gate,
        cell.visibility,
        cell.docs_per_sec,
        cell.pace
            .map_or(String::new(), |p| format!(" (holder {p}/s)")),
        f.rate,
        ms(percentile(&f.refresh, 50)),
        ms(percentile(&f.refresh, 99)),
        f.fell_back,
        f.refresh_failed,
        f.refresh.len(),
        ms(percentile(&f.visible, 50)),
        ms(percentile(&f.visible, 99)),
        ms(percentile(&f.keep_age, 99)),
        ms(f.keep_age.last().copied().unwrap_or_default()),
        f.kept_records,
        f.kept_bytes / 1024,
        f.dropped,
        f.commits,
        gate,
        f.short,
        f.busy,
        per(f.gets),
        per(f.puts),
        f.gets as f64 / f.elapsed,
        f.puts as f64 / f.elapsed,
        f.cpu,
    );
}

#[test]
#[ignore = "measurement, run by hand"]
fn refresh_visibility_and_keep_under_each_gate_mode_and_rate() {
    let secs: u64 = std::env::var("REFRESH_GATE_MEASURE_SECS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(30);
    let mut cells = Vec::new();
    for gate in ["off", "observe", "enforce"] {
        for visibility in ["everywhere", "owner"] {
            for docs_per_sec in [10, 100, 1000] {
                cells.push(Cell {
                    gate,
                    visibility,
                    docs_per_sec,
                    pace: None,
                    pressure: false,
                    refreshes: true,
                    refresh_interval: "1s",
                    doc_bytes: 200,
                });
            }
        }
    }
    cells.push(Cell {
        gate: "enforce",
        visibility: "everywhere",
        docs_per_sec: 1000,
        pace: Some("256kb"),
        pressure: false,
        refreshes: true,
        refresh_interval: "1s",
        doc_bytes: 200,
    });
    println!(
        "seconds a cell: {secs}; latency: the Java shell profile (GET 20-30 ms, PUT 40-60 ms)"
    );
    println!(
        "| gate | visibility | docs/s | acked/s | refresh p50 / p99 ms | fell back / failed / refreshes | visible p50 / p99 ms | keep age p99 / max ms | kept max records / bytes | dropped | commits | gate ms a commit | short/busy | GETs / PUTs a commit | GETs / PUTs a second | CPU s a node |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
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
    for (i, cell) in cells.iter().enumerate() {
        if only.is_some_and(|o| o != i) || from.is_some_and(|f| i < f) {
            continue;
        }
        let figures = measure(i, "ebs-refresh-gate-measure", *cell, secs);
        print(*cell, &figures);
    }
}
