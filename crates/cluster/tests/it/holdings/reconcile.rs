//! docs/specs/ebs-holdings AC-9: a restarted process makes its record
//! name exactly what it holds on disk.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_blob::StateStore;
use oss_cluster::holdings::{CHUNKS, Holdings, HoldingsError, Reconciled, chunk_of};
use oss_format::encode_holdings_chunk;

use crate::holdings::counted::Counted;
use crate::holdings::{chunk_key, claim, in_chunk, read, sorted};

// docs/specs/ebs-holdings AC-9
#[test]
fn ac9_a_restart_records_exactly_what_it_holds_with_one_read_a_chunk() {
    let state = Counted::new();
    let first = claim(&state, "e1");
    let kept = in_chunk("u-kept", 3, 0);
    let dropped = in_chunk("u-dropped", 3, 1);
    let gone = in_chunk("u-gone", 9, 0);
    let untouched = in_chunk("u-untouched", 11, 0);
    first
        .apply(&[&kept, &dropped, &gone, &untouched], &[])
        .unwrap();

    let mut second = claim(&state, "e2");
    let found = in_chunk("u-found", 20, 0);
    let before = state.calls();
    let done = second.reconcile(&[&kept, &untouched, &found]).unwrap();
    let after = state.calls();
    assert_eq!(
        done,
        Reconciled {
            added: 1,
            removed: 2,
            written: 4,
            ..Reconciled::default()
        },
        "chunks 3, 9 and 20 change; 11 is rewritten under the new process"
    );
    assert_eq!(
        sorted(&[&kept, &untouched, &found]),
        read(&state),
        "the record names exactly what is held"
    );
    // The first process never took the summary over, so it is not trusted:
    // the summary read, one read a chunk, an owner read before each chunk
    // written that this process did not write (three another wrote, one
    // new), one swap a chunk written, and the summary's takeover (every
    // bit) and its exact bits once every chunk is read.
    assert_eq!(after.0 - before.0, 1 + CHUNKS + 4);
    assert_eq!(after.1 - before.1, 4 + 2);
    assert_eq!(after.2, 0, "no listing");

    let again = state.calls();
    let done = second.reconcile(&[&kept, &untouched, &found]).unwrap();
    assert_eq!(done, Reconciled::default());
    assert_eq!(state.calls(), again, "a reconciled record: no request");

    // The first process, still running, can change no chunk it wrote.
    assert!(matches!(
        first.remove(&untouched),
        Err(HoldingsError::Fenced)
    ));
    // (A name its stale cache already shows is no write and no error; its
    // confirmation is then refused by the owner check.)
    let late = first.add(&in_chunk("u-late", 3, 0));
    assert!(matches!(late, Err(HoldingsError::Fenced)), "{late:?}");
    assert_eq!(sorted(&[&kept, &untouched, &found]), read(&state));
}

// docs/specs/ebs-holdings AC-9
#[test]
fn ac9_a_chunk_changed_between_its_read_and_its_write_still_names_every_held_shard() {
    let state = Counted::new();
    let first = claim(&state, "e1");
    let kept = in_chunk("u-kept", 3, 0);
    let other = in_chunk("u-other", 3, 0);
    let new = in_chunk("u-new", 3, 0);
    first.apply(&[&kept, &other], &[]).unwrap();
    let mut second = claim(&state, "e2");
    // The first process drops `kept` right after the reconcile reads the chunk.
    let dropped = encode_holdings_chunk("e1", [other.as_str()].into_iter());
    *state.rewrite_after_read.lock().unwrap() = Some((chunk_key(3), Some(dropped.into_bytes())));
    second.reconcile(&[&kept, &new]).unwrap();
    assert_eq!(read(&state), sorted(&[&kept, &new]));
}

// docs/specs/ebs-holdings AC-9
#[test]
fn ac9_a_corrupt_or_full_chunk_is_skipped_and_the_rest_reconciled() {
    let state = Counted::with_max(64);
    let first = claim(&state, "e1");
    let gone = in_chunk("g", 6, 0);
    first.add(&gone).unwrap();
    state.inner.create(&chunk_key(2), b"not a chunk").unwrap();
    let mut second = claim(&state, "e2");
    let many: Vec<String> = (0..4).map(|i| in_chunk("u-many-long-name", 8, i)).collect();
    let mut held: Vec<&str> = many.iter().map(String::as_str).collect();
    held.push("bad\nname");
    let done = second.reconcile(&held).unwrap();
    assert_eq!(
        (done.skipped, done.refused, done.removed, done.written),
        (2, 1, 1, 1),
        "chunk 2 does not decode, chunk 8 does not fit; chunk 6 is cleared"
    );
}

// docs/specs/ebs-holdings AC-9
#[test]
fn ac9_a_reconcile_that_failed_midway_runs_again_to_the_exact_set() {
    let state = Counted::new();
    let first = claim(&state, "e1");
    let a = in_chunk("u-a", 1, 0);
    let b = in_chunk("u-b", 7, 0);
    first.apply(&[&a, &b], &[]).unwrap();
    let mut second = claim(&state, "e2");
    let c = in_chunk("u-c", 9, 0);
    *state.swap_error.lock().unwrap() = Some(oss_blob::BlobError::Unavailable);
    assert!(second.reconcile(&[&c]).is_err());
    *state.swap_error.lock().unwrap() = None;
    state.fail_next.store(false, Ordering::Relaxed);
    second.reconcile(&[&c]).unwrap();
    assert_eq!(read(&state), sorted(&[&c]));
}

// docs/specs/ebs-holdings AC-9
#[test]
fn ac9_an_empty_record_and_nothing_held_write_the_summary_alone() {
    let state = Counted::new();
    let mut holdings = claim(&state, "e1");
    let before = state.calls();
    assert_eq!(holdings.reconcile(&[]).unwrap(), Reconciled::default());
    let after = state.calls();
    assert_eq!(
        (after.0 - before.0, after.1 - before.1),
        (1 + CHUNKS, 2),
        "no summary to trust: every chunk read; the summary taken over, then its exact bits"
    );
}

// docs/specs/ebs-holdings AC-9
#[test]
fn ac9_a_fenced_process_changes_nothing() {
    let state = Counted::new();
    let old = claim(&state, "e1");
    let name = in_chunk("u-old", 4, 0);
    old.add(&name).unwrap();
    let mut stale = claim(&state, "e2");
    drop(claim(&state, "e3"));
    assert!(matches!(stale.reconcile(&[]), Err(HoldingsError::Fenced)));
    assert_eq!(read(&state), sorted(&[&name]), "nothing removed");

    let done = stale.reconcile(&["bad\nname"]);
    assert!(matches!(done, Err(HoldingsError::Fenced)), "{done:?}");
    assert_eq!(chunk_of(&name), 4);
}

// docs/specs/ebs-accept EA-vi design: lines a start drops go to repair.
/// A record of `e1` naming a held, a lost (named) and a gone shard, and
/// `e2`'s claim of it.
fn dropping_rig() -> (Arc<Counted>, Holdings, String, Vec<String>) {
    let state = Counted::new();
    let first = claim(&state, "e1");
    let kept = in_chunk("u-kept", 3, 0);
    let lost = oss_format::holding_line(&in_chunk("u-lost", 3, 1), Some("logs"));
    let gone = in_chunk("u-gone", 9, 0);
    first.apply(&[&kept, &lost, &gone], &[]).unwrap();
    let second = claim(&state, "e2");
    let mut want = vec![lost, gone];
    want.sort();
    (state, second, kept, want)
}

#[test]
fn a_reconcile_hands_the_lines_it_drops_with_their_index_before_the_write() {
    let (state, mut second, kept, want) = dropping_rig();
    let mut dropped = Vec::new();
    // The summary's takeover comes first.
    let swaps = state.swaps.load(Ordering::Relaxed) + 1;
    second
        .reconcile_dropping(&[&kept], &mut |lines| {
            assert_eq!(
                state.swaps.load(Ordering::Relaxed),
                swaps + dropped.len().min(1),
                "handed before its chunk is written"
            );
            dropped.extend_from_slice(lines);
            true
        })
        .unwrap();
    dropped.sort();
    assert_eq!(dropped, want, "with the index name the record kept");
    let mut again = Vec::new();
    second
        .reconcile_dropping(&[&kept], &mut |lines| {
            again.extend_from_slice(lines);
            true
        })
        .unwrap();
    assert!(again.is_empty(), "a reconciled record drops nothing more");
}

#[test]
fn a_line_the_caller_does_not_keep_stays_recorded() {
    let (state, mut second, kept, want) = dropping_rig();
    let done = second.reconcile_dropping(&[&kept], &mut |_| false).unwrap();
    assert_eq!(done.skipped, 2, "both chunks with a dropped line");
    let mut recorded = read(&state);
    recorded.sort();
    for line in &want {
        let shard = oss_format::holding_key(line);
        assert!(
            recorded.iter().any(|r| r == shard),
            "{shard} kept in {recorded:?}"
        );
    }
}

#[test]
fn a_write_whose_answer_is_lost_has_handed_its_lines_already() {
    let (state, mut second, kept, want) = dropping_rig();
    state.lose_next.store(true, Ordering::Relaxed);
    let mut dropped = Vec::new();
    // The lost answer is retried, or fails the call that then runs again.
    for _ in 0..2 {
        if second
            .reconcile_dropping(&[&kept], &mut |lines| {
                dropped.extend_from_slice(lines);
                true
            })
            .is_ok()
        {
            break;
        }
    }
    dropped.sort();
    dropped.dedup();
    assert_eq!(dropped, want);
    assert_eq!(read(&state), vec![kept]);
}

#[test]
fn a_line_another_writer_adds_before_the_write_is_handed_too() {
    let (state, mut second, kept, want) = dropping_rig();
    // The older process records `late` right after the reconcile reads
    // chunk 3, so the first swap conflicts and the chunk is read again.
    let lost = want.iter().find(|l| l.contains("u-lost")).unwrap().clone();
    let late = oss_format::holding_line(&in_chunk("u-late", 3, 2), Some("logs"));
    // A chunk's lines are in order of their shard names.
    let mut lines = [kept.as_str(), lost.as_str(), late.as_str()];
    lines.sort_unstable_by_key(|l| oss_format::holding_key(l));
    let value = encode_holdings_chunk("e1", lines.into_iter());
    *state.rewrite_after_read.lock().unwrap() = Some((chunk_key(3), Some(value.into_bytes())));
    let mut dropped = Vec::new();
    second
        .reconcile_dropping(&[&kept], &mut |lines| {
            dropped.extend_from_slice(lines);
            true
        })
        .unwrap();
    assert!(dropped.contains(&late), "{dropped:?}");
    assert_eq!(read(&state), vec![kept]);
}
