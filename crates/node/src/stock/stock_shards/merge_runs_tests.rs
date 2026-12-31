//! A copy's merges running without its lock: the copy takes writes and
//! refreshes while one runs, publishes it, commits it at the next write,
//! and ends one in flight before its engine is shut or reopened.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::sync_channel;
use std::time::{Duration, Instant};

use super::upkeep::{Knobs, SHARD_INACTIVE};

use super::search::tests::{Member, member_with, state, write};
use super::shards::lock;
use super::slot::Slot;
use crate::writer::MergeConfig;

const MAPPING: &str = r#"{"_doc":{"properties":{"n":{"type":"long"},"tag":{"type":"keyword"}}}}"#;

/// A member whose copy merges as soon as two segments fill a tier.
fn merging(name: &str) -> Member {
    let state = state(
        MAPPING,
        &[
            ("index.merge.policy.segments_per_tier", "2"),
            ("index.merge.policy.max_merge_at_once", "10"),
        ],
    );
    member_with(name, state, |committed| {
        let on = MergeConfig {
            enabled: true,
            stock_off_lock: true,
            ..MergeConfig::off()
        };
        super::StockMerging::of(&on, committed)
    })
}

fn slot(member: &Member) -> Arc<std::sync::Mutex<Slot>> {
    member.stock.slot(&member.shard).expect("held")
}

/// Writes `n` documents, each refreshed into a segment of its own.
fn segments(member: &Member, from: i64, n: i64) {
    for i in from..from.saturating_add(n) {
        let id = format!("d{i}");
        write(member, &[(id.as_str(), i, "t")]);
        lock(&slot(member)).with(|s| s.refresh().expect("refresh"));
    }
}

fn wait_idle(slot: &std::sync::Mutex<Slot>) {
    for _ in 0..2_000 {
        if !lock(slot).merges.running() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("the merge did not end");
}

fn committed_segments(slot: &std::sync::Mutex<Slot>) -> usize {
    let dir = lock(slot).directory().expect("open");
    lucene_index::segment_infos::read_latest(dir.as_ref())
        .expect("a commit")
        .segments
        .len()
}

#[test]
fn bulks_and_refreshes_go_on_while_a_merge_runs_and_the_next_write_commits_it() {
    let member = merging("stock-merge-runs");
    let slot = slot(&member);
    let (started, on_start) = sync_channel(0);
    let (go, gate) = sync_channel(0);
    *lock(&slot).merges.pause.lock().unwrap() = Some((started, gate));
    segments(&member, 0, 3);
    // Taken by the refresh that filled the tier, held before it runs.
    on_start
        .recv_timeout(Duration::from_secs(30))
        .expect("a merge started");
    assert!(lock(&slot).merges.running());
    // The copy is free meanwhile: bulks, refreshes and another full tier.
    segments(&member, 3, 3);
    assert_eq!(committed_segments(&slot), 6, "nothing merged yet");
    go.send(()).unwrap();
    wait_idle(&slot);
    // The publish starts the next merge the tier wants, which runs too.
    assert!(lock(&slot).merges.published.load(Ordering::Relaxed) >= 1);
    assert_eq!(committed_segments(&slot), 6, "published, not committed");
    // The next write commits it.
    write(&member, &[("d6", 6, "t")]);
    let after = committed_segments(&slot);
    assert!(after < 6, "{after} segments after the merge");
    lock(&slot).engine(|s| s.refresh().expect("refresh"));
    let docs = lock(&slot).engine(|s| s.shard().live_docs()).flatten();
    assert_eq!(docs, Some(7));
}

#[test]
fn shutting_the_copy_ends_its_merge_and_deletes_what_it_wrote() {
    let member = merging("stock-merge-shut");
    let slot = slot(&member);
    let (started, on_start) = sync_channel(0);
    let (go, gate) = sync_channel(0);
    *lock(&slot).merges.pause.lock().unwrap() = Some((started, gate));
    segments(&member, 0, 3);
    on_start
        .recv_timeout(Duration::from_secs(30))
        .expect("a merge started");
    let dir = lock(&slot).directory().expect("open");
    let before: Vec<String> = lucene_store::Directory::list_all(dir.as_ref()).unwrap();
    // Shut holding the copy, the merge let go only after: the shut aborts
    // it and waits for its run.
    let shut = {
        let slot = Arc::clone(&slot);
        std::thread::spawn(move || lock(&slot).shut(false))
    };
    std::thread::sleep(Duration::from_millis(50));
    go.send(()).unwrap();
    shut.join().unwrap().expect("shut");
    assert!(!lock(&slot).merges.running());
    assert_eq!(lock(&slot).merges.published.load(Ordering::Relaxed), 0);
    let after: Vec<String> = lucene_store::Directory::list_all(dir.as_ref()).unwrap();
    let new: Vec<&String> = after
        .iter()
        .filter(|f| !before.contains(f) && *f != "write.lock")
        .collect();
    assert!(new.is_empty(), "the aborted merge left {new:?}");
}

#[test]
fn a_copy_reset_during_a_merge_reopens_without_it() {
    let member = merging("stock-merge-reset");
    let slot = slot(&member);
    let (started, on_start) = sync_channel(0);
    let (go, gate) = sync_channel(0);
    *lock(&slot).merges.pause.lock().unwrap() = Some((started, gate));
    segments(&member, 0, 3);
    on_start
        .recv_timeout(Duration::from_secs(30))
        .expect("a merge started");
    lock(&slot).engine(|s| s.set_global_checkpoint(2));
    let reset = {
        let slot = Arc::clone(&slot);
        std::thread::spawn(move || lock(&slot).reset_to_global_checkpoint(1))
    };
    std::thread::sleep(Duration::from_millis(50));
    go.send(()).unwrap();
    reset.join().unwrap().expect("reset");
    assert!(!lock(&slot).merges.running());
    assert_eq!(lock(&slot).merges.published.load(Ordering::Relaxed), 0);
    // The reopened engine merges again, under a new segment name.
    segments(&member, 3, 2);
    wait_idle(&slot);
    lock(&slot).engine(|s| s.refresh().expect("refresh"));
    let docs = lock(&slot).engine(|s| s.shard().live_docs()).flatten();
    assert_eq!(docs, Some(5));
}

#[test]
fn the_upkeep_commits_a_merge_published_on_a_copy_no_longer_written() {
    let member = merging("stock-merge-idle");
    let slot = slot(&member);
    let (started, on_start) = sync_channel(0);
    let (go, gate) = sync_channel(0);
    *lock(&slot).merges.pause.lock().unwrap() = Some((started, gate));
    segments(&member, 0, 3);
    on_start
        .recv_timeout(Duration::from_secs(30))
        .expect("a merge started");
    let tend = |at: Instant| {
        member
            .stock
            .tend((&member.shard, &slot), Knobs::default(), at)
    };
    // The copy goes idle and has its one idle flush while the merge runs.
    let now = Instant::now();
    tend(now);
    assert!(tend(now + SHARD_INACTIVE).flushed, "the idle flush");
    assert!(!tend(now + SHARD_INACTIVE).flushed, "only one");
    go.send(()).unwrap();
    wait_idle(&slot);
    assert!(lock(&slot).merges.published.load(Ordering::Relaxed) >= 1);
    assert_eq!(committed_segments(&slot), 3, "published, not committed");
    let later = now + SHARD_INACTIVE + Duration::from_secs(1);
    assert!(tend(later).flushed, "the upkeep commits the merge");
    let after = committed_segments(&slot);
    assert!(after < 3, "{after} segments committed after the merge");
    assert!(!tend(later).flushed, "and flushes no more");
}
