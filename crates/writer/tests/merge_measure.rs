//! Merge amplification and what a commit's copies cost, per merge setting:
//! one shard ingesting 1 KiB records with a refresh every 200 documents,
//! each refresh published through a real `ShardPublisher` over the
//! in-memory emulator. Not a pass/fail test: it prints the numbers
//! `docs/specs/ebs-merge-copies/RESULTS.md` records, and is ignored so
//! `cargo test` does not run it.
//!
//! ```text
//! cargo test -p oss-writer --release --test merge_measure -- --ignored --nocapture
//! MERGE_SIZES_MIB=16 MERGE_TIERS=8,32 MERGE_CAPS_MIB=64 MERGE_UPDATES=0 \
//!   cargo test -p oss-writer --release --test merge_measure -- --ignored --nocapture
//! ```
//!
//! What each column counts:
//! - ingested: source bytes sent, updates included;
//! - flushed: bytes of the segments refreshes wrote;
//! - merged: bytes of the segments merges wrote, committed or not;
//! - scratch: other bytes written then deleted unsynced (compound-file
//!   parts, commit attempts);
//! - copy: bytes of the files each published commit adds to the one before
//!   (what a holder or a reader's local copy fetches);
//! - GETs: each commit's added files grouped as the publisher uploads them
//!   (one blob a segment, the commit points in the last one), each blob
//!   fetched in runs of at most 16 MiB;
//! - PUTs: the emulator's count over every publish (segment blobs and the
//!   register swap);
//! - segs / files: the last commit's, what a cold open reads.

// ARITH: measurement code over small counts; an overflow panics, which fails it.
#![allow(
    clippy::arithmetic_side_effects,
    clippy::disallowed_methods,
    clippy::print_stdout,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation
)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lucene_store::{ByteBuffersDirectory, Directory, FsIndexOutput, Input, Lock, Result};
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::ShardRef;
use oss_writer::index::knn::open_writer;
use oss_writer::index::{Expect, MergeGate, MergeGuard, MergeSettings, Shard};
use oss_writer::mapping::{Mapping, ParseOptions};
use oss_writer::publish::{ShardPublisher, segment_name};

const MIB: u64 = 1 << 20;
const RECORD: usize = 1024;
const REFRESH_EVERY: u64 = 200;
const RUN: u64 = 16 * MIB;
const SHARD: ShardRef<'static> = ShardRef {
    index: "logs",
    uuid: "u1",
    shard: 0,
};

fn env_list(name: &str, default: &[u64]) -> Vec<u64> {
    std::env::var(name).map_or_else(
        |_| default.to_vec(),
        |v| v.split(',').filter_map(|s| s.trim().parse().ok()).collect(),
    )
}

/// What a directory saw written: the files each sync named (one sync a
/// commit, its new files) and the files deleted before any sync named them.
#[derive(Default)]
struct Seen {
    syncs: Vec<Vec<(String, u64)>>,
    synced: BTreeSet<String>,
    unsynced_deleted: u64,
}

struct Counting {
    inner: ByteBuffersDirectory,
    seen: Mutex<Seen>,
}

impl Counting {
    fn new() -> Self {
        Self {
            inner: ByteBuffersDirectory::new(),
            seen: Mutex::new(Seen::default()),
        }
    }

    fn syncs(&self) -> usize {
        self.seen.lock().expect("seen").syncs.len()
    }
}

impl Directory for Counting {
    fn list_all(&self) -> Result<Vec<String>> {
        self.inner.list_all()
    }
    fn open(&self, name: &str) -> Result<Input> {
        self.inner.open(name)
    }
    fn file_length(&self, name: &str) -> Result<u64> {
        self.inner.file_length(name)
    }
    fn create_output(&self, name: &str) -> Result<FsIndexOutput> {
        self.inner.create_output(name)
    }
    fn create_temp_output(&self, prefix: &str, suffix: &str) -> Result<FsIndexOutput> {
        self.inner.create_temp_output(prefix, suffix)
    }
    fn sync(&self, names: &[String]) -> Result<()> {
        let mut sized = Vec::with_capacity(names.len());
        for name in names {
            sized.push((name.clone(), self.inner.file_length(name)?));
        }
        let mut seen = self.seen.lock().expect("seen");
        // A commit point's own sync (`pending_segments_N`) is not a commit's
        // new files.
        if !names.iter().all(|n| n.starts_with("pending_segments_")) {
            seen.syncs.push(sized);
        }
        seen.synced.extend(names.iter().cloned());
        self.inner.sync(names)
    }
    fn rename(&self, source: &str, dest: &str) -> Result<()> {
        let mut seen = self.seen.lock().expect("seen");
        if seen.synced.remove(source) {
            seen.synced.insert(dest.to_owned());
        }
        drop(seen);
        self.inner.rename(source, dest)
    }
    fn delete_file(&self, name: &str) -> Result<()> {
        let len = self.inner.file_length(name).unwrap_or(0);
        let mut seen = self.seen.lock().expect("seen");
        if !seen.synced.contains(name) {
            seen.unsynced_deleted += len;
        }
        drop(seen);
        self.inner.delete_file(name)
    }
    fn sync_meta_data(&self) -> Result<()> {
        self.inner.sync_meta_data()
    }
    fn obtain_lock(&self, name: &str) -> Result<Box<dyn Lock>> {
        self.inner.obtain_lock(name)
    }
    fn pending_deletions(&self) -> Result<BTreeSet<String>> {
        self.inner.pending_deletions()
    }
}

struct Admit;

impl MergeGate for Admit {
    fn try_start(&self, _bytes: u64) -> Option<Box<dyn MergeGuard>> {
        Some(Box::new(()))
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// A 1 KiB log record: a timestamp, a level and a message of skewed words.
fn record(rng: &mut Rng, ts: u64) -> Vec<u8> {
    const LEVELS: [&str; 4] = ["info", "warn", "error", "debug"];
    let mut msg = String::with_capacity(RECORD);
    let head = format!(
        "{{\"ts\":{ts},\"level\":\"{}\",\"msg\":\"",
        LEVELS[(rng.next() % 4) as usize]
    );
    while head.len() + msg.len() + 8 < RECORD {
        let span = rng.next() % 4000 + 1;
        let word = rng.next() % span;
        msg.push_str(&format!("w{word:x} "));
    }
    let mut body = head.into_bytes();
    body.extend_from_slice(msg.as_bytes());
    body.resize(RECORD - 2, b' ');
    body.extend_from_slice(b"\"}");
    body
}

#[derive(Clone, Copy)]
struct Cell {
    size_mib: u64,
    tier: u64,
    cap_mib: u64,
    updates_pct: u64,
}

#[derive(Default)]
struct Tally {
    ingested: u64,
    flushed: u64,
    merged: u64,
    copy: u64,
    gets: u64,
    publishes: u64,
    segments_max: usize,
}

/// Splits a refresh's syncs into the new segments' bytes and the rest
/// (`.liv` and doc-values generations of older segments, commit points):
/// a segment is new when its name was never seen in an earlier sync.
fn new_segment_bytes(sync: &[(String, u64)], known: &mut BTreeSet<String>) -> u64 {
    let fresh: BTreeSet<String> = sync
        .iter()
        .map(|(n, _)| segment_name(n).to_owned())
        .filter(|s| s.starts_with('_') && !known.contains(s))
        .collect();
    let bytes = sync
        .iter()
        .filter(|(n, _)| fresh.contains(segment_name(n)))
        .map(|(_, len)| len)
        .sum();
    known.extend(fresh);
    bytes
}

fn run(cell: Cell) {
    let started = Instant::now();
    let dir = Counting::new();
    let mapping = Mapping::parse_pinned(
        br#"{"properties":{"ts":{"type":"long"},"level":{"type":"keyword"},"msg":{"type":"text"}}}"#,
        ParseOptions::default(),
    )
    .expect("mapping");
    let (writer, derived) = open_writer(&dir, &mapping).expect("writer");
    let settings = MergeSettings {
        segments_per_tier: cell.tier as usize,
        max_merge_at_once: cell.tier as usize,
        max_merged_segment_bytes: cell.cap_mib * MIB,
    };
    let mut shard = Shard::new(&dir, writer, mapping, 1, Box::new(|| 0))
        .expect("shard")
        .with_derived_source(derived)
        .with_merging(settings, Arc::new(Admit));
    let store = Arc::new(Emulator::new(1 << 40, 7));
    let mut publisher = ShardPublisher::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", &SHARD)
        .expect("publisher");

    let live_target = cell.size_mib * MIB / RECORD as u64;
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let mut tally = Tally::default();
    let mut known = BTreeSet::new();
    let mut published: BTreeMap<String, u64> = BTreeMap::new();
    let (mut live, mut writes) = (0u64, 0u64);
    while live < live_target {
        let update = live > 0 && rng.next() % 100 < cell.updates_pct;
        let id = if update {
            rng.next() % live
        } else {
            live += 1;
            live - 1
        };
        let body = record(&mut rng, writes);
        tally.ingested += body.len() as u64;
        shard
            .index(&id.to_string(), &body, false, &Expect::default())
            .expect("indexed");
        writes += 1;
        if writes % REFRESH_EVERY == 0 || live == live_target {
            let before = dir.syncs();
            shard.refresh().expect("refresh");
            let syncs: Vec<Vec<(String, u64)>> =
                dir.seen.lock().expect("seen").syncs[before..].to_vec();
            // A refresh commits what it flushed, then what a merge made.
            if let Some(flush) = syncs.first() {
                tally.flushed += new_segment_bytes(flush, &mut known);
            }
            for merge in syncs.iter().skip(1) {
                tally.merged += new_segment_bytes(merge, &mut known);
            }
            let files = shard.committed_files().expect("files");
            let mut added: BTreeMap<&str, u64> = BTreeMap::new();
            let mut commit_points = 0u64;
            let mut now = BTreeMap::new();
            for f in &files {
                let len = dir.file_length(f).expect("length");
                if !published.contains_key(f) {
                    if f.starts_with("segments") {
                        commit_points += len;
                    } else {
                        *added.entry(segment_name(f)).or_default() += len;
                    }
                }
                now.insert(f.clone(), len);
            }
            // The publisher carries the commit points in the last fresh
            // segment's blob, or in a blob of their own when none is fresh.
            match added.values_mut().next_back() {
                Some(last) => *last += commit_points,
                None => {
                    added.insert("segments", commit_points);
                }
            }
            for bytes in added.values() {
                tally.copy += bytes;
                tally.gets += bytes.div_ceil(RUN).max(1);
            }
            publisher
                .publish(&dir, &files, 1, "node-1", writes as i64, writes)
                .expect("publish");
            tally.publishes += 1;
            published = now;
            tally.segments_max = tally.segments_max.max(
                files
                    .iter()
                    .map(|f| segment_name(f))
                    .filter(|s| s.starts_with('_'))
                    .collect::<BTreeSet<_>>()
                    .len(),
            );
        }
    }
    let files = shard.committed_files().expect("files");
    let segments = files
        .iter()
        .map(|f| segment_name(f))
        .filter(|s| s.starts_with('_'))
        .collect::<BTreeSet<_>>()
        .len();
    let scratch = dir.seen.lock().expect("seen").unsynced_deleted;
    let puts = store.meter().count(S3Op::Put);
    let uploaded = store.meter().bytes_written();
    // The copy count is the publisher's uploads less its manifests: every
    // added file is uploaded once, and manifests are a few percent.
    assert!(
        tally.copy <= uploaded && uploaded <= tally.copy + tally.copy / 8,
        "copy {} B against {uploaded} B uploaded",
        tally.copy
    );
    let mib = tally.ingested as f64 / MIB as f64;
    println!(
        "| {} MiB | {}/{} | {} MiB | {}% | {:.0} | {:.1} | {:.1} | {:.1} | {:.2} | {:.2} | {:.2} | {:.1} | {segments} ({}) | {} | {} | {:.0} s |",
        cell.size_mib,
        cell.tier,
        cell.tier,
        cell.cap_mib,
        cell.updates_pct,
        mib,
        tally.flushed as f64 / MIB as f64,
        tally.merged as f64 / MIB as f64,
        scratch as f64 / MIB as f64,
        tally.merged as f64 / tally.flushed.max(1) as f64,
        tally.copy as f64 / tally.ingested as f64,
        tally.gets as f64 / mib,
        puts as f64 / mib,
        tally.segments_max,
        files.len(),
        tally.publishes,
        started.elapsed().as_secs_f64(),
    );
}

#[test]
#[ignore = "a measurement; run with --ignored --release"]
fn merge_amplification_and_copy_cost() {
    println!("provisional: one shard on the in-memory directory and emulator, sandbox CPU");
    println!(
        "| shard | tier/at once | cap | updates | ingested MiB | flushed MiB | merged MiB | scratch MiB | merged/flushed | copy B/B ingested | GETs/MiB | PUTs/MiB | end segs (max) | end files | publishes | time |"
    );
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|---|");
    for size_mib in env_list("MERGE_SIZES_MIB", &[16, 256]) {
        for updates_pct in env_list("MERGE_UPDATES", &[0, 50]) {
            for cap_mib in env_list("MERGE_CAPS_MIB", &[64, 512]) {
                for tier in env_list("MERGE_TIERS", &[8, 16, 32]) {
                    run(Cell {
                        size_mib,
                        tier,
                        cap_mib,
                        updates_pct,
                    });
                }
            }
        }
    }
}
