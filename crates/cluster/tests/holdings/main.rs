//! docs/specs/ebs-holdings over `MemState`, counting calls with a wrapper.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_blob::{BlobError, StateStore};
use oss_cluster::holdings::{ATTEMPTS, CHUNKS, Holdings, HoldingsError, MAX_NAME, chunk_of};
use oss_format::holdings_chunk_key;

mod counted;
mod fencing;
mod named;
mod parallel;
mod pending;
mod prune;
mod reconcile;
mod summary;

use counted::Counted;

pub(crate) fn claim(state: &Arc<Counted>, ephemeral: &str) -> Holdings {
    Holdings::claim(
        Arc::clone(state) as Arc<dyn StateStore>,
        "b/",
        "node-1",
        ephemeral,
    )
    .unwrap()
}

pub(crate) fn read(state: &Counted) -> Vec<String> {
    let mut found = Vec::new();
    Holdings::read(state, "b/", "node-1", &mut |s| found.push(s.to_owned())).unwrap();
    found.sort();
    found
}

pub(crate) fn sorted(names: &[&str]) -> Vec<String> {
    let mut all: Vec<String> = names.iter().map(|n| (*n).to_owned()).collect();
    all.sort();
    all
}

pub(crate) fn names(n: usize) -> Vec<String> {
    (0..n).map(|i| format!("uuid-{i}/{}", i % 7)).collect()
}

/// The `skip`th name `{prefix}{i}/0` in chunk `chunk`.
pub(crate) fn in_chunk(prefix: &str, chunk: usize, skip: usize) -> String {
    (0..)
        .map(|i| format!("{prefix}{i}/0"))
        .filter(|n| chunk_of(n) == chunk)
        .nth(skip)
        .unwrap()
}

pub(crate) fn chunk_key(chunk: usize) -> String {
    holdings_chunk_key("b/", "node-1", chunk).unwrap()
}

// docs/specs/ebs-holdings AC-1
#[test]
fn ac1_a_change_writes_its_chunk_once_and_no_change_reads_or_writes_nothing() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    assert_eq!(state.calls(), (1, 1, 0), "a claim is one read and one swap");
    drop(claim(&state, "e1"));
    assert_eq!(state.calls(), (2, 1, 0), "claimed already: no swap");
    holdings.add("u1/0").unwrap();
    assert_eq!(
        state.calls(),
        (4, 2, 0),
        "creating a chunk: one read of it, one of the owner, one swap"
    );
    holdings.add("u1/0").unwrap();
    holdings
        .remove(&in_chunk("u-not-held", chunk_of("u1/0"), 0))
        .unwrap();
    assert_eq!(
        state.calls(),
        (4, 2, 0),
        "a steady process makes no request"
    );
    holdings.remove("u1/0").unwrap();
    holdings.remove("u1/0").unwrap();
    assert_eq!(state.calls(), (4, 3, 0), "its own chunk: no owner read");
    let elsewhere = in_chunk(
        "u-elsewhere",
        chunk_of("u1/0").saturating_add(1) % CHUNKS,
        0,
    );
    holdings.remove(&elsewhere).unwrap();
    assert_eq!(
        state.calls(),
        (5, 3, 0),
        "nothing to remove from an absent chunk: one read"
    );
}

// docs/specs/ebs-holdings AC-2
#[test]
fn ac2_a_fresh_reader_finds_exactly_the_shards_held_with_one_read_a_chunk_and_no_listing() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    let all = names(300);
    for name in &all {
        holdings.add(name).unwrap();
    }
    for name in all.iter().step_by(3) {
        holdings.remove(name).unwrap();
    }
    let before = state.calls();
    let found = read(&state);
    let mut kept: Vec<String> = all
        .iter()
        .enumerate()
        .filter(|(i, _)| i % 3 != 0)
        .map(|(_, n)| n.clone())
        .collect();
    kept.sort();
    assert_eq!(found, kept);
    let after = state.calls();
    assert_eq!(after.0.saturating_sub(before.0), CHUNKS);
    assert_eq!((after.1, after.2), (before.1, 0), "no write, no listing");
}

// docs/specs/ebs-holdings AC-2: a chunk past the first read buffer
#[test]
fn ac2_a_chunk_past_64_kib_is_read_whole_with_one_more_read() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    let pad = format!("{}big", "x".repeat(480));
    let long: Vec<String> = (0..)
        .map(|i| format!("{pad}{i}/0"))
        .filter(|n| chunk_of(n) == 5)
        .take(140)
        .collect();
    let refs: Vec<&str> = long.iter().map(String::as_str).collect();
    holdings.apply(&refs, &[]).unwrap();
    let before = state.calls().0;
    assert_eq!(read(&state).len(), refs.len());
    assert_eq!(
        state.calls().0.saturating_sub(before),
        CHUNKS.saturating_add(1)
    );
}

// docs/specs/ebs-holdings AC-3
#[test]
fn ac3_a_batch_writes_each_chunk_it_changes_once() {
    let state = Counted::new();
    let holdings = claim(&state, "e1");
    let base = state.calls();
    let all = names(200);
    let refs: Vec<&str> = all.iter().map(String::as_str).collect();
    let chunks: BTreeSet<usize> = refs.iter().map(|n| chunk_of(n)).collect();
    holdings.apply(&refs, &[]).unwrap();
    assert_eq!(
        state.calls(),
        (
            base.0.saturating_add(chunks.len().saturating_mul(2)),
            base.1.saturating_add(chunks.len()),
            0
        )
    );
    holdings.apply(&refs[..10], &refs[10..20]).unwrap();
    let touched: BTreeSet<usize> = refs[10..20].iter().map(|n| chunk_of(n)).collect();
    let swaps = base
        .1
        .saturating_add(chunks.len())
        .saturating_add(touched.len());
    assert_eq!(state.calls().1, swaps);
    assert_eq!(read(&state).len(), 190);
    holdings.apply(&["a/0"], &["a/0"]).unwrap();
    assert!(
        read(&state).contains(&"a/0".to_owned()),
        "a name in both is added"
    );
}

// docs/specs/ebs-holdings AC-5
#[test]
fn ac5_an_ambiguous_write_error_ends_with_the_change_applied_once() {
    let state = Counted::new();
    state.fail_next.store(true, Ordering::Relaxed);
    drop(claim(&state, "e0"));
    assert_eq!(
        state.calls().1,
        2,
        "the claim did not apply: swapped once more"
    );
    let state = Counted::new();
    state.lose_next.store(true, Ordering::Relaxed);
    let holdings = claim(&state, "e1");
    assert_eq!(state.calls().1, 1, "the reread found the claim applied");
    state.lose_next.store(true, Ordering::Relaxed);
    holdings.add("u1/0").unwrap();
    assert_eq!(
        state.calls().1,
        2,
        "the reread found it applied: no second swap"
    );
    assert_eq!(read(&state), ["u1/0"]);
    state.lose_next.store(true, Ordering::Relaxed);
    holdings.remove("u1/0").unwrap();
    assert_eq!(
        state.calls().1,
        3,
        "the reread found it applied: no second swap"
    );
    assert!(read(&state).is_empty());
    state.fail_next.store(true, Ordering::Relaxed);
    holdings.add("u1/0").unwrap();
    assert_eq!(state.calls().1, 5, "not applied: written once more");
    assert_eq!(read(&state), ["u1/0"]);
}

// docs/specs/ebs-holdings AC-6
#[test]
fn ac6_bad_names_and_ids_are_refused_before_any_request() {
    let state = Counted::new();
    let long = "x".repeat(MAX_NAME.saturating_add(1));
    for bad in ["", "a/b", "a b", "a\n", long.as_str()] {
        let refused = Holdings::claim(Arc::clone(&state) as Arc<dyn StateStore>, "b/", bad, "e1");
        assert!(
            matches!(refused, Err(HoldingsError::Refused(_))),
            "node {bad:?}"
        );
    }
    for bad in ["", "a b", "a\n", "a\x7f", long.as_str()] {
        let refused = Holdings::claim(Arc::clone(&state) as Arc<dyn StateStore>, "b/", "n", bad);
        assert!(
            matches!(refused, Err(HoldingsError::Refused(_))),
            "ephemeral {bad:?}"
        );
    }
    let refused = Holdings::claim(Arc::clone(&state) as Arc<dyn StateStore>, "b", "n", "e1");
    assert!(matches!(refused, Err(HoldingsError::Refused(_))), "base");
    assert_eq!(state.calls(), (0, 0, 0));
    let holdings = claim(&state, "e1");
    let before = state.calls();
    for bad in ["", "a\nb", "a\r", "a\tb", long.as_str()] {
        assert!(
            matches!(holdings.add(bad), Err(HoldingsError::Refused(_))),
            "{bad:?}"
        );
        assert!(
            matches!(
                holdings.apply(&["ok/0"], &[bad]),
                Err(HoldingsError::Refused(_))
            ),
            "{bad:?}"
        );
    }
    assert_eq!(state.calls(), before);
}

// docs/specs/ebs-holdings AC-6: the store's bound and its errors
#[test]
fn ac6_a_full_chunk_and_store_errors_are_returned_and_write_nothing() {
    let state = Counted::with_max(30);
    let holdings = claim(&state, "e1");
    let first = "u-first/0";
    holdings.add(first).unwrap();
    let full = in_chunk("u-a-much-longer-name-", chunk_of(first), 0);
    let before = state.calls();
    assert_eq!(holdings.add(&full), Err(HoldingsError::Full));
    assert_eq!(
        state.calls(),
        before,
        "refused from the cached chunk, nothing sent"
    );
    assert_eq!(read(&state), [first]);

    let state = Counted::new();
    let holdings = claim(&state, "e1");
    *state.swap_error.lock().unwrap() = Some(BlobError::CapacityExceeded);
    let swaps = state.calls().1;
    assert_eq!(
        holdings.add("u1/0"),
        Err(HoldingsError::Store(BlobError::CapacityExceeded))
    );
    assert_eq!(
        state.calls().1,
        swaps.saturating_add(1),
        "a definite error is not retried"
    );
    *state.swap_error.lock().unwrap() = Some(BlobError::Unexpected(400));
    assert_eq!(
        holdings.add("u1/0"),
        Err(HoldingsError::Store(BlobError::Unexpected(400)))
    );
    assert_eq!(
        state.calls().1,
        swaps.saturating_add(2),
        "nor is an unexpected status"
    );
    let swaps = swaps.saturating_add(1);
    *state.swap_error.lock().unwrap() = None;
    state.always_conflict.store(true, Ordering::Relaxed);
    assert_eq!(
        holdings.add("u1/0"),
        Err(HoldingsError::Store(BlobError::Conflict))
    );
    assert_eq!(
        state.calls().1,
        swaps.saturating_add(1).saturating_add(ATTEMPTS)
    );
    state.always_conflict.store(false, Ordering::Relaxed);
    *state.read_error.lock().unwrap() = Some(BlobError::Unavailable);
    assert_eq!(
        holdings.add("u2/0"),
        Err(HoldingsError::Store(BlobError::Unavailable))
    );
    *state.read_error.lock().unwrap() = None;
    state
        .inner
        .swap(&chunk_key(chunk_of("u3/0")), 0, b"not a chunk")
        .unwrap();
    assert!(matches!(
        holdings.add("u3/0"),
        Err(HoldingsError::Corrupt(_))
    ));
}

// docs/specs/ebs-holdings AC-8
#[test]
fn ac8_a_name_lives_in_the_same_chunk_on_every_node() {
    // Literal chunks: a change moves every existing record.
    assert_eq!(chunk_of("u1/0"), 248);
    assert_eq!(chunk_of("index-uuid/12"), 566);
    assert!(
        (0..1000)
            .map(|i| chunk_of(&format!("s{i}/0")))
            .all(|c| c < CHUNKS)
    );
}
