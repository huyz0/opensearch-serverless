//! Recall against exact search, graph-build memory and search time of a
//! shard's `knn_vector` field, at a size the environment names. Not a
//! pass/fail test: it prints the numbers `docs/knn-measurements.md` records,
//! and is ignored so `cargo test` does not run it.
//!
//! ```text
//! KNN_N=100000 KNN_DIM=128 KNN_SPACE=l2 KNN_DATA=clustered \
//!   cargo test -p oss-writer --release --test knn_measure -- --ignored --nocapture
//! ```
//!
//! Its own binary, because the counting allocator is process-wide.

// ARITH: measurement code over small counts; an overflow panics, which fails it.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::disallowed_methods,
    clippy::print_stdout,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use std::sync::{Arc, Mutex};
use std::time::Instant;

use lucene_index::index_writer::IndexWriter;
use lucene_index::segment_info::LuceneVersion;
use lucene_search::directory_reader::DirectoryReader;
use lucene_search::knn_search::{KnnTarget, knn_top_hits};
use lucene_search::query::{BooleanQuery, Clause, TermQuery};
use lucene_store::{ByteBuffersDirectory, Directory, MmapDirectory};
use oss_testkit::{CountingAllocator, PeakWindow, TempDir, counting_allocator};
use oss_writer::index::{Expect, MergeSettings, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};

#[path = "knn_measure/merge.rs"]
mod merge;
use merge::MergeMeter;

#[global_allocator]
static ALLOC: CountingAllocator = counting_allocator();
static MEASUREMENT: Mutex<()> = Mutex::new(());

const VERSION: LuceneVersion = LuceneVersion {
    major: 10,
    minor: 4,
    bugfix: 0,
};

fn env<T: std::str::FromStr>(name: &str, default: T) -> T {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn unit(&mut self) -> f32 {
        (self.next() >> 40) as f32 / (1u64 << 24) as f32
    }
    /// Roughly normal: the sum of four uniforms, centred and scaled.
    fn gauss(&mut self) -> f32 {
        (self.unit() + self.unit() + self.unit() + self.unit() - 2.0) * 1.7
    }
}

fn vectors(n: usize, dim: usize, clustered: bool, rng: &mut Rng, centres: &[Vec<f32>]) -> Vec<f32> {
    let mut out = Vec::with_capacity(n * dim);
    for _ in 0..n {
        if clustered {
            let c = &centres[(rng.next() % centres.len() as u64) as usize];
            out.extend(c.iter().map(|x| x + 0.3 * rng.gauss()));
        } else {
            out.extend((0..dim).map(|_| rng.gauss()));
        }
    }
    out
}

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The plugin's score of a pair, the order the engine ranks by.
fn score(space: &str, a: &[f32], b: &[f32]) -> f32 {
    match space {
        "l2" => {
            let d: f32 = a.iter().zip(b).map(|(x, y)| (x - y) * (x - y)).sum();
            1.0 / (1.0 + d)
        }
        "cosinesimil" => (1.0 + dot(a, b) / (dot(a, a).sqrt() * dot(b, b).sqrt())) / 2.0,
        _ => {
            let d = dot(a, b);
            if d < 0.0 { 1.0 / (1.0 - d) } else { d + 1.0 }
        }
    }
}

fn rss_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    status
        .lines()
        .find(|l| l.starts_with("VmHWM:"))
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

#[test]
#[ignore = "a measurement, run by hand"]
fn measure() {
    let _measurement = MEASUREMENT.lock().expect("measurement lock");
    let n: usize = env("KNN_N", 100_000);
    let dim: usize = env("KNN_DIM", 128);
    let space: String = env("KNN_SPACE", "l2".to_owned());
    let clustered = env("KNN_DATA", "clustered".to_owned()) == "clustered";
    let batch: usize = env("KNN_BATCH", n);
    let queries: usize = env("KNN_QUERIES", 100);
    let m: usize = env("KNN_M", 16);
    let ef: usize = env("KNN_EF", 100);
    let method: String = env("KNN_METHOD", "hnsw".to_owned());
    let merge = env("KNN_MERGE", false);
    let file_backed = env("KNN_FILE_BACKED", false);
    let check_merge = env("KNN_CHECK_MERGE_RESERVATION", false);
    assert!(
        !check_merge || merge,
        "enable KNN_MERGE to check its reservation"
    );

    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let centres: Vec<Vec<f32>> = (0..100)
        .map(|_| (0..dim).map(|_| 2.0 * rng.gauss()).collect())
        .collect();
    let data = vectors(n, dim, clustered, &mut rng, &centres);
    let qs = vectors(queries, dim, clustered, &mut rng, &centres);

    let method_mapping = match method.as_str() {
        "hnsw" => format!(
            r#"{{"name":"hnsw","engine":"lucene","space_type":"{space}","parameters":{{"m":{m},"ef_construction":{ef}}}}}"#
        ),
        "ivf" | "disk_hnsw" => {
            assert_eq!(space, "l2", "native measurements use float L2");
            format!(r#"{{"name":"{method}","engine":"extended","space_type":"l2"}}"#)
        }
        _ => panic!("unknown KNN_METHOD {method}"),
    };
    let mapping = format!(
        r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":{dim},"method":{method_mapping}}}}}}}"#
    );
    let mapping = Mapping::parse_with(
        mapping.as_bytes(),
        ParseOptions {
            knn: Some(true),
            ..ParseOptions::default()
        },
    )
    .expect("mapping");
    let temp = file_backed.then(|| TempDir::new("knn-writer-measure"));
    let dir: Box<dyn Directory> = match &temp {
        Some(temp) => Box::new(MmapDirectory::with_read_threshold(temp.path(), 0)),
        None => Box::new(ByteBuffersDirectory::new()),
    };
    let mut w = IndexWriter::open(dir.as_ref(), Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mut shard = Shard::new(dir.as_ref(), w, mapping, 1, Box::new(|| 0)).expect("shard");
    let merges = MergeMeter::new(check_merge);
    if merge {
        shard = shard.with_merging(
            MergeSettings {
                segments_per_tier: 2,
                max_merge_at_once: 3,
                max_merged_segment_bytes: 64 << 20,
            },
            Arc::new(merges.clone()),
        );
    }

    let started = Instant::now();
    let ingest = PeakWindow::start(&ALLOC);
    let mut refresh_peak = 0usize;
    let mut buffered = 0usize;
    let mut text = String::new();
    for (i, v) in data.chunks(dim).enumerate() {
        text.clear();
        text.push_str(r#"{"v":["#);
        for (j, x) in v.iter().enumerate() {
            if j > 0 {
                text.push(',');
            }
            text.push_str(&x.to_string());
        }
        text.push_str("]}");
        shard
            .index(&format!("d{i}"), text.as_bytes(), false, &Expect::default())
            .expect("index");
        if (i + 1) % batch == 0 || i + 1 == n {
            buffered = buffered.max(shard.indexing_buffer_bytes());
            let window = PeakWindow::start(&ALLOC);
            shard.refresh().expect("refresh");
            refresh_peak = refresh_peak.max(window.peak_bytes());
        }
    }
    let index_secs = started.elapsed().as_secs_f64();
    if check_merge {
        assert_eq!(shard.merge_failures(), 0, "refresh skipped a failed merge");
    }
    drop(shard);
    let (ingest_peak, ingest_live) = (ingest.peak_bytes(), ingest.live_bytes());
    let commits = dir.list_all().expect("files");
    let required = match method.as_str() {
        "ivf" => &[".ivm", ".ivp", ".ivv"][..],
        "disk_hnsw" => &[".dhm", ".dhc", ".dhn"][..],
        _ => &[][..],
    };
    for suffix in required {
        assert!(
            commits.iter().any(|file| file.ends_with(suffix)),
            "missing {suffix}; increase KNN_BATCH or KNN_N"
        );
    }

    let reader = DirectoryReader::open(dir.as_ref()).expect("open");
    let segments = reader.open_segments().expect("segments");
    let open = segments.as_open_segments();
    if check_merge {
        assert!(open.len() < n.div_ceil(batch), "no merge was committed");
    }
    println!(
        "config: method={method} file_backed={file_backed} n={n} dim={dim} space={space} data={} m={m} ef_construction={ef} batch={batch} segments={}",
        if clustered { "clustered" } else { "uniform" },
        open.len()
    );
    println!(
        "build: index+refresh {index_secs:.1}s, buffered vectors+docs peak {} MiB (raw vectors {} MiB), refresh peak above its start {} MiB, process VmHWM {} MiB",
        buffered >> 20,
        (n * dim * 4) >> 20,
        refresh_peak >> 20,
        rss_kib() >> 10
    );
    println!(
        "ingest: peak above its start {} MiB, held after (the segments in the directory) {} MiB, transient {} MiB",
        ingest_peak >> 20,
        ingest_live >> 20,
        ingest_peak.saturating_sub(ingest_live) >> 20
    );
    if merge {
        merges.report();
    }
    println!(
        "build bytes: buffered={buffered}, refresh_peak={refresh_peak}, ingest_peak={ingest_peak}, held={ingest_live}"
    );

    for k in [10usize, 100] {
        let mut hit = 0usize;
        let mut total_us = 0u128;
        for q in qs.chunks(dim) {
            let t = Instant::now();
            let got =
                knn_top_hits(&open, "v", &KnnTarget::Float(q.to_vec()), k, k, None).expect("knn");
            total_us += t.elapsed().as_micros();
            let mut exact: Vec<(f32, usize)> = data
                .chunks(dim)
                .enumerate()
                .map(|(i, v)| (score(&space, q, v), i))
                .collect();
            exact.sort_by(|a, b| b.0.total_cmp(&a.0));
            let truth: std::collections::HashSet<usize> =
                exact.iter().take(k).map(|(_, i)| *i).collect();
            hit += got
                .iter()
                .filter(|h| truth.contains(&(h.doc_id as usize)))
                .count();
        }
        println!(
            "recall@{k}: {:.4} over {queries} queries, mean search {:.2} ms",
            hit as f64 / (k * queries) as f64,
            total_us as f64 / queries as f64 / 1000.0
        );
    }
}

/// Recall and latency of a filtered `knn` search across filter
/// selectivities. The filter is a set of `g` keyword values chosen
/// independently of the vector (uncorrelated), so `s` of 100 values pass
/// `s` percent. Truth is exact search over the passing documents.
///
/// ```text
/// KNN_N=100000 KNN_DIM=128 KNN_BATCH=100000 \
///   cargo test -p oss-writer --release --test knn_measure filtered -- --ignored --nocapture
/// ```
#[test]
#[ignore = "a measurement, run by hand"]
fn measure_filtered() {
    let _measurement = MEASUREMENT.lock().expect("measurement lock");
    let n: usize = env("KNN_N", 100_000);
    let dim: usize = env("KNN_DIM", 128);
    let batch: usize = env("KNN_BATCH", n);
    let queries: usize = env("KNN_QUERIES", 50);
    let k: usize = env("KNN_K", 10);
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let centres: Vec<Vec<f32>> = (0..100)
        .map(|_| (0..dim).map(|_| 2.0 * rng.gauss()).collect())
        .collect();
    let data = vectors(n, dim, true, &mut rng, &centres);
    let qs = vectors(queries, dim, true, &mut rng, &centres);
    let group: Vec<usize> = (0..n).map(|_| (rng.next() % 100) as usize).collect();
    let mapping = format!(
        r#"{{"properties":{{"v":{{"type":"knn_vector","dimension":{dim},"method":{{"name":"hnsw","engine":"lucene","space_type":"l2","parameters":{{"m":16,"ef_construction":100}}}}}},"g":{{"type":"keyword"}},"b2":{{"type":"keyword"}},"b10":{{"type":"keyword"}}}}}}"#
    );
    let mapping = Mapping::parse_with(
        mapping.as_bytes(),
        ParseOptions {
            knn: Some(true),
            ..ParseOptions::default()
        },
    )
    .expect("mapping");
    let dir = ByteBuffersDirectory::new();
    let mut w = IndexWriter::open(&dir, Vec::new(), "Lucene104", VERSION).expect("writer");
    w.enable_explicit_documents().expect("explicit");
    let mut shard = Shard::new(&dir, w, mapping, 1, Box::new(|| 0)).expect("shard");
    let mut text = String::new();
    for (i, v) in data.chunks(dim).enumerate() {
        text.clear();
        text.push_str(r#"{"v":["#);
        for (j, x) in v.iter().enumerate() {
            if j > 0 {
                text.push(',');
            }
            text.push_str(&x.to_string());
        }
        text.push_str(&format!(
            r#"],"g":"g{}","b2":"b{}","b10":"b{}"}}"#,
            group[i],
            group[i] % 2,
            group[i] % 10
        ));
        shard
            .index(&format!("d{i}"), text.as_bytes(), false, &Expect::default())
            .expect("index");
        if (i + 1) % batch == 0 || i + 1 == n {
            shard.refresh().expect("refresh");
        }
    }
    drop(shard);
    let reader = DirectoryReader::open(&dir).expect("open");
    let segments = reader.open_segments().expect("segments");
    let open = segments.as_open_segments();
    println!(
        "config: n={n} dim={dim} k={k} segments={} queries={queries}",
        open.len()
    );
    println!(
        "selectivity | passing | recall@{k} | knn ms | exact-scan ms (scalar, filtered docs only)"
    );
    for pct in [100usize, 90, 50, 25, 10, 5, 1] {
        let filter = (pct < 100).then(|| {
            Clause::Boolean(Box::new(BooleanQuery {
                should: (0..pct)
                    .map(|g| Clause::Term(TermQuery::new("g", format!("g{g}").into_bytes())))
                    .collect(),
                ..BooleanQuery::default()
            }))
        });
        let passing: Vec<usize> = (0..n).filter(|i| group[*i] < pct).collect();
        let (mut hit, mut knn_us, mut exact_us) = (0usize, 0u128, 0u128);
        for q in qs.chunks(dim) {
            let t = Instant::now();
            let got = knn_top_hits(
                &open,
                "v",
                &KnnTarget::Float(q.to_vec()),
                k,
                k,
                filter.as_ref(),
            )
            .expect("knn");
            knn_us += t.elapsed().as_micros();
            let t = Instant::now();
            let mut exact: Vec<(f32, usize)> = passing
                .iter()
                .map(|&i| (score("l2", q, &data[i * dim..(i + 1) * dim]), i))
                .collect();
            exact.sort_by(|a, b| b.0.total_cmp(&a.0));
            exact_us += t.elapsed().as_micros();
            let truth: std::collections::HashSet<usize> =
                exact.iter().take(k).map(|(_, i)| *i).collect();
            hit += got
                .iter()
                .filter(|h| truth.contains(&(h.doc_id as usize)))
                .count();
        }
        println!(
            "{pct:>3}% | {:>6} | {:.3} | {:.2} | {:.2}",
            passing.len(),
            hit as f64 / (k * queries) as f64,
            knn_us as f64 / queries as f64 / 1000.0,
            exact_us as f64 / queries as f64 / 1000.0
        );
    }
    println!("single-term filter | passing | recall@{k} | knn ms");
    for (label, field, term, pass) in [
        (
            "50% b2=b0",
            "b2",
            "b0",
            (0..n)
                .filter(|i| group[*i].is_multiple_of(2))
                .collect::<Vec<_>>(),
        ),
        (
            "10% b10=b0",
            "b10",
            "b0",
            (0..n)
                .filter(|i| group[*i].is_multiple_of(10))
                .collect::<Vec<_>>(),
        ),
        (
            "1% g=g0",
            "g",
            "g0",
            (0..n).filter(|i| group[*i] == 0).collect::<Vec<_>>(),
        ),
    ] {
        let filter = Clause::Term(TermQuery::new(field, term.as_bytes().to_vec()));
        let (mut hit, mut knn_us) = (0usize, 0u128);
        for q in qs.chunks(dim) {
            let t = Instant::now();
            let got = knn_top_hits(
                &open,
                "v",
                &KnnTarget::Float(q.to_vec()),
                k,
                k,
                Some(&filter),
            )
            .expect("knn");
            knn_us += t.elapsed().as_micros();
            let mut exact: Vec<(f32, usize)> = pass
                .iter()
                .map(|&i| (score("l2", q, &data[i * dim..(i + 1) * dim]), i))
                .collect();
            exact.sort_by(|a, b| b.0.total_cmp(&a.0));
            let truth: std::collections::HashSet<usize> =
                exact.iter().take(k).map(|(_, i)| *i).collect();
            hit += got
                .iter()
                .filter(|h| truth.contains(&(h.doc_id as usize)))
                .count();
        }
        println!(
            "{label:<12} | {:>6} | {:.3} | {:.2}",
            pass.len(),
            hit as f64 / (k * queries) as f64,
            knn_us as f64 / queries as f64 / 1000.0
        );
    }
}
