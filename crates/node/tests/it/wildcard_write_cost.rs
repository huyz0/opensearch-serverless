//! docs/specs/wildcard-field AC-8: write cost per document of a `wildcard` field against a `keyword`.
#![cfg(feature = "writer")]

use std::time::Instant;

use lucene_store::ByteBuffersDirectory;
use oss_writer::index::knn::open_writer;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};

use crate::support::wildcard::line;

const DOCS: u32 = 300_000;

/// A log-shaped document: the line plus six other fields, `wide` or not.
fn body(i: u32, wide: bool) -> String {
    if !wide {
        return serde_json::json!({ "line": line(i) }).to_string();
    }
    let levels = ["INFO", "WARN", "ERROR", "DEBUG"];
    let statuses = [200, 301, 404, 500];
    serde_json::json!({
        "line": line(i),
        "ts": 1_700_000_000_000_i64 + i64::from(i) * 37,
        "level": levels[(i % 4) as usize],
        "service": format!("svc-{}", i % 50),
        "host": format!("host-{}", i % 400),
        "status": statuses[(i % 4) as usize],
        "bytes": i64::from(i) * 13 % 100_000,
        "message": format!("request {} handled by worker {}", i, i % 16),
    })
    .to_string()
}

fn run(field_type: &str, wide: bool) -> (f64, f64) {
    let others = if wide {
        r#","ts":{"type":"date","format":"epoch_millis"},"level":{"type":"keyword"},"service":{"type":"keyword"},"host":{"type":"keyword"},"status":{"type":"integer"},"bytes":{"type":"long"},"message":{"type":"text"}"#
    } else {
        ""
    };
    let text = format!(r#"{{"properties":{{"line":{{"type":"{field_type}"}}{others}}}}}"#);
    let mapping = Mapping::parse_with(
        text.as_bytes(),
        ParseOptions {
            wildcard: true,
            ..ParseOptions::default()
        },
    )
    .expect("mapping");
    let dir = ByteBuffersDirectory::new();
    let (writer, derived) = open_writer(&dir, &mapping).expect("writer");
    let mut shard = Shard::new(&dir, writer, mapping, 1, Box::new(|| 0))
        .expect("shard")
        .with_derived_source(derived);
    let bodies: Vec<String> = (0..DOCS).map(|i| body(i, wide)).collect();
    let cpu0 = cpu_seconds();
    let t = Instant::now();
    for (i, body) in bodies.iter().enumerate() {
        shard
            .index(&i.to_string(), body.as_bytes(), false, &Expect::default())
            .expect("indexed");
    }
    shard.refresh().expect("refresh");
    (t.elapsed().as_secs_f64(), cpu_seconds() - cpu0)
}

/// User plus system CPU seconds of this process.
fn cpu_seconds() -> f64 {
    let stat = std::fs::read_to_string("/proc/self/stat").expect("stat");
    let rest = stat.rsplit_once(')').expect("comm").1;
    let f: Vec<&str> = rest.split_whitespace().collect();
    let ticks: f64 = f[11].parse::<f64>().expect("utime") + f[12].parse::<f64>().expect("stime");
    ticks / 100.0
}

// docs/specs/wildcard-field AC-8
#[test]
#[ignore = "a measurement, run on request"]
fn the_wildcard_field_write_cost_against_keyword() {
    for wide in [false, true] {
        run("keyword", wide);
        for round in 0..3 {
            let (kw, kc) = run("keyword", wide);
            let (wc, cc) = run("wildcard", wide);
            eprintln!(
                "wide={wide} round {round}: {DOCS} docs: keyword {kw:.2}s wall {kc:.2}s cpu; wildcard {wc:.2}s wall {cc:.2}s cpu; ratio wall {:.2}x cpu {:.2}x",
                wc / kw,
                cc / kc
            );
        }
    }
}
