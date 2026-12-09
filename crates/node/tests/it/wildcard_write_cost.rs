//! docs/specs/wildcard-field AC-8: write cost per document of a `wildcard` field against a `keyword`.
#![cfg(feature = "writer")]

use std::time::Instant;

use lucene_store::ByteBuffersDirectory;
use oss_writer::index::knn::open_writer;
use oss_writer::index::{Expect, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};

use crate::support::wildcard::line;

const DOCS: u32 = 300_000;

fn run(field_type: &str) -> (f64, f64) {
    let text = format!(r#"{{"properties":{{"line":{{"type":"{field_type}"}}}}}}"#);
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
    let bodies: Vec<String> = (0..DOCS)
        .map(|i| serde_json::json!({ "line": line(i) }).to_string())
        .collect();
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
    run("keyword");
    for round in 0..3 {
        let (kw, kc) = run("keyword");
        let (wc, cc) = run("wildcard");
        eprintln!(
            "round {round}: {DOCS} docs: keyword {kw:.2}s wall {kc:.2}s cpu; wildcard {wc:.2}s wall {cc:.2}s cpu; ratio wall {:.2}x cpu {:.2}x",
            wc / kw,
            cc / kc
        );
    }
}
