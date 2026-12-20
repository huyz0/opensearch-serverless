//! docs/specs/ebs-recopy-time: a lost record's chunks are read several
//! at once, with one read a chunk as before.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use oss_blob::BlobError;
use oss_cluster::holdings::{CHUNKS, Holdings};

use super::claim;
use super::counted::Counted;

#[test]
fn a_records_chunks_are_read_several_at_once_with_one_read_each() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    let names: Vec<String> = (0..200).map(|n| format!("u{n}/0")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    holdings.apply(&refs, &[]).unwrap();
    *state.read_delay.lock().unwrap() = Some(Duration::from_millis(2));
    let before = state.reads.load(Ordering::Relaxed);
    let started = Instant::now();
    let mut found = Vec::new();
    Holdings::read_lines(&*state, "b/", "node-1", &mut |s, _| {
        found.push(s.to_owned())
    })
    .unwrap();
    let took = started.elapsed();
    found.sort();
    let mut want = names.clone();
    want.sort();
    assert_eq!(found, want, "every line, once");
    assert_eq!(
        state.reads.load(Ordering::Relaxed) - before,
        CHUNKS,
        "one read a chunk"
    );
    assert!(
        state.most_reading.load(Ordering::SeqCst) > 1,
        "reads overlap"
    );
    // One after another, 1,024 reads of 2 ms take over 2 s.
    assert!(took < Duration::from_millis(1_800), "{took:?}");

    // The clear reads the same way, and deletes every repaired chunk.
    state.most_reading.store(0, Ordering::SeqCst);
    let before = state.reads.load(Ordering::Relaxed);
    let started = Instant::now();
    let cleared = Holdings::clear(&*state, "b/", "node-1", "e1", &|_| true).unwrap();
    assert!(started.elapsed() < Duration::from_millis(1_800));
    assert!(state.most_reading.load(Ordering::SeqCst) > 1);
    // The owner register, then each chunk.
    assert_eq!(state.reads.load(Ordering::Relaxed) - before, CHUNKS + 1);
    assert_eq!(cleared.kept, 0);
    assert!(cleared.deleted > 0);
    let mut left = Vec::new();
    Holdings::read_lines(&*state, "b/", "node-1", &mut |s, _| left.push(s.to_owned())).unwrap();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_failed_read_stops_the_walk_with_its_error() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    holdings.apply(&["u1/0", "u2/0"], &[]).unwrap();
    *state.read_error.lock().unwrap() = Some(BlobError::Unavailable);
    let before = state.reads.load(Ordering::Relaxed);
    let read = Holdings::read_lines(&*state, "b/", "node-1", &mut |_, _| {});
    assert!(read.is_err(), "{read:?}");
    // The reads already started end; the rest never start.
    let reads = state.reads.load(Ordering::Relaxed) - before;
    assert!(reads < CHUNKS, "{reads}");
}

#[test]
fn chunks_a_clear_keeps_come_back_in_chunk_order() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    let names: Vec<String> = (0..300).map(|n| format!("u{n}/0")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    holdings.apply(&refs, &[]).unwrap();
    let mut kept = Vec::new();
    Holdings::clear_chunks(&*state, "b/", "node-1", "e1", (&|_| false, None), &mut kept).unwrap();
    assert!(kept.len() > 1);
    assert!(kept.windows(2).all(|w| w[0] < w[1]), "{kept:?}");
}
