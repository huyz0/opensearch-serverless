//! docs/specs/ebs-holdings AC-10: a restart reads the chunks the summary
//! marks, not all 1,024.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_blob::StateStore;
use oss_cluster::holdings::{CHUNKS, Holdings, HoldingsError};
use oss_format::{
    CHUNK_WORDS, decode_holdings_summary, encode_holdings_chunk, encode_holdings_summary,
    holdings_summary_key,
};
use oss_testkit::budget;

use crate::holdings::counted::Counted;
use crate::holdings::{chunk_key, claim, in_chunk, read, sorted};

/// Reads, swaps and deletes so far.
fn requests(state: &Counted) -> usize {
    let (reads, swaps, _) = state.calls();
    reads
        .saturating_add(swaps)
        .saturating_add(state.deletes.load(Ordering::Relaxed))
}

fn summary_key() -> String {
    holdings_summary_key("b/", "node-1").unwrap()
}

/// The summary's writer and the chunks it marks.
fn summary(state: &Counted) -> (String, Vec<usize>) {
    let mut buf = [0u8; 512];
    let read = state.inner.read(&summary_key(), &mut buf).unwrap().unwrap();
    let (writer, bits) = decode_holdings_summary(&buf[..read.len]).unwrap();
    let marked = (0..CHUNKS)
        .filter(|c| bits[c / 64] & (1 << (c % 64)) != 0)
        .collect();
    (writer.to_owned(), marked)
}

/// A process `e1` that reconciled holding `held`, and the store.
fn reconciled(held: &[&str]) -> (Arc<Counted>, Holdings) {
    let state = Counted::new();
    let mut first = claim(&state, "e1");
    first.reconcile(held).unwrap();
    (state, first)
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_restart_holding_nothing_reads_the_summary_and_no_chunk() {
    let (state, _first) = reconciled(&[]);
    assert_eq!(summary(&state), ("e1".to_owned(), vec![]));
    let before = requests(&state);
    let mut second = claim(&state, "e2");
    second.reconcile(&[]).unwrap();
    let measured = requests(&state) - before;
    assert_eq!(state.calls().2, 0, "no listing");
    assert_eq!(summary(&state), ("e2".to_owned(), vec![]));
    budget::check(
        "ebs.holdings.start_idle.requests",
        measured as u64,
        "owner read and swap, summary read and swap",
    );
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_restart_reads_only_the_chunks_marked_and_records_exactly_what_it_holds() {
    let a = in_chunk("u-a", 3, 0);
    let b = in_chunk("u-b", 3, 1);
    let c = in_chunk("u-c", 9, 0);
    let (state, first) = reconciled(&[&a]);
    first.add(&b).unwrap();
    first.add(&c).unwrap();
    assert_eq!(
        summary(&state).1,
        vec![3, 9],
        "each bit set before its chunk"
    );
    drop(first);
    let before = requests(&state);
    let mut second = claim(&state, "e2");
    second.reconcile(&[&a, &b, &c]).unwrap();
    let measured = requests(&state) - before;
    assert_eq!(read(&state), sorted(&[&a, &b, &c]));
    budget::check(
        "ebs.holdings.start_held.requests",
        measured as u64,
        "owner read and swap, summary read and swap, two chunk reads, and for each chunk the earlier process wrote an owner read and a rewrite",
    );

    // A held shard in an unmarked chunk: its bit set at the takeover, the
    // chunk created with no read.
    let d = in_chunk("u-d", 20, 0);
    let mut third = claim(&state, "e3");
    let reads = state.calls().0;
    third.reconcile(&[&a, &b, &c, &d]).unwrap();
    assert_eq!(summary(&state).1, vec![3, 9, 20]);
    assert_eq!(
        state.calls().0 - reads,
        1 + 2 + 3,
        "the summary, chunks 3 and 9, and an owner read before each chunk written"
    );
    assert_eq!(read(&state), sorted(&[&a, &b, &c, &d]));
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_summary_not_written_by_the_previous_owner_is_not_trusted() {
    let gone = in_chunk("u-gone", 40, 0);
    let (state, first) = reconciled(&[]);
    // An older binary, or a process that died before its reconcile, writes
    // a chunk the summary does not mark.
    drop(first);
    let blind = claim(&state, "e2");
    blind.add(&gone).unwrap();
    let mut third = claim(&state, "e3");
    let reads = state.calls().0;
    let done = third.reconcile(&[]).unwrap();
    assert_eq!(done.removed, 1);
    assert!(state.calls().0 - reads > CHUNKS, "every chunk read");
    assert!(read(&state).is_empty());
    // Every other bit cleared; chunk 40, emptied by this process, keeps
    // its bit until a later start deletes it.
    assert_eq!(summary(&state), ("e3".to_owned(), vec![40]));
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_an_empty_chunk_another_process_wrote_is_deleted_and_its_writer_fenced() {
    let name = in_chunk("u-e", 5, 0);
    let (state, first) = reconciled(&[]);
    first.add(&name).unwrap();
    first.remove(&name).unwrap();
    assert_eq!(summary(&state).1, vec![5], "an empty chunk keeps its bit");
    let mut second = claim(&state, "e2");
    let done = second.reconcile(&[]).unwrap();
    assert_eq!(done.deleted, 1);
    assert_eq!(
        summary(&state).1,
        Vec::<usize>::new(),
        "deleted: bit cleared"
    );
    // The older process's next write into its own chunk finds it gone and
    // is fenced by the owner check.
    assert!(matches!(first.add(&name), Err(HoldingsError::Fenced)));
    assert!(read(&state).is_empty());
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_trusted_bit_of_an_absent_chunk_stays_until_a_full_read() {
    let (state, first) = reconciled(&[]);
    drop(first);
    // `e1` crashed after marking chunk 7 and before creating it.
    let mut bits = [0u64; CHUNK_WORDS];
    bits[0] = 1 << 7;
    let mut buf = [0u8; 512];
    let at = state.inner.read(&summary_key(), &mut buf).unwrap().unwrap();
    state
        .inner
        .swap(
            &summary_key(),
            at.generation,
            encode_holdings_summary("e1", &bits).as_bytes(),
        )
        .unwrap();
    let mut second = claim(&state, "e2");
    second.reconcile(&[]).unwrap();
    assert_eq!(
        summary(&state).1,
        vec![7],
        "an older process may still create it"
    );
    // A chunk that process creates late is found by the next start.
    let late = in_chunk("u-late", 7, 0);
    state
        .inner
        .create(
            &chunk_key(7),
            encode_holdings_chunk("e1", [late.as_str()].into_iter()).as_bytes(),
        )
        .unwrap();
    let mut third = claim(&state, "e3");
    let done = third.reconcile(&[]).unwrap();
    assert_eq!(done.removed, 1);
    assert!(read(&state).is_empty());
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_an_older_process_marking_a_chunk_after_the_takeover_is_fenced() {
    let (state, first) = reconciled(&[]);
    let mut second = claim(&state, "e2");
    second.reconcile(&[]).unwrap();
    let late = first.add(&in_chunk("u-late", 11, 0));
    assert!(matches!(late, Err(HoldingsError::Fenced)), "{late:?}");
    assert!(read(&state).is_empty());
    assert_eq!(summary(&state), ("e2".to_owned(), vec![]));
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_takeover_whose_answer_is_lost_reads_its_own_summary_back() {
    let name = in_chunk("u-n", 2, 0);
    let (state, first) = reconciled(&[&name]);
    drop(first);
    let mut second = claim(&state, "e2");
    state.lose_next.store(true, Ordering::Relaxed);
    second.reconcile(&[&name]).unwrap();
    assert_eq!(summary(&state), ("e2".to_owned(), vec![2]));
    assert_eq!(read(&state), sorted(&[&name]));
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_chunk_written_before_the_first_reconcile_is_marked_and_reconciled() {
    let (state, first) = reconciled(&[]);
    drop(first);
    let mut second = claim(&state, "e2");
    let early = in_chunk("u-early", 30, 0);
    second.add(&early).unwrap();
    assert_eq!(summary(&state).1, Vec::<usize>::new(), "not taken over yet");
    second.reconcile(&[]).unwrap();
    assert!(read(&state).is_empty(), "not held: dropped");
    let mut third = claim(&state, "e3");
    third.reconcile(&[]).unwrap();
    assert!(read(&state).is_empty());
    assert_eq!(
        summary(&state).1,
        Vec::<usize>::new(),
        "deleted at the third start"
    );
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_full_read_keeps_the_bits_the_summary_it_found_marked() {
    let (state, first) = reconciled(&[]);
    drop(first);
    // `e1` marked chunk 7; a process between never took the summary over.
    let mut bits = [0u64; CHUNK_WORDS];
    bits[0] = 1 << 7;
    let mut buf = [0u8; 512];
    let at = state.inner.read(&summary_key(), &mut buf).unwrap().unwrap();
    state
        .inner
        .swap(
            &summary_key(),
            at.generation,
            encode_holdings_summary("e1", &bits).as_bytes(),
        )
        .unwrap();
    drop(claim(&state, "e2"));
    let mut third = claim(&state, "e3");
    third.reconcile(&[]).unwrap();
    assert_eq!(summary(&state), ("e3".to_owned(), vec![7]));
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_bits_a_failed_reconcile_decided_to_clear_are_cleared_when_it_runs_again() {
    let empty = in_chunk("u-e", 5, 0);
    let dropped = in_chunk("u-d", 9, 0);
    let (state, first) = reconciled(&[]);
    first.add(&empty).unwrap();
    first.remove(&empty).unwrap();
    first.add(&dropped).unwrap();
    let mut second = claim(&state, "e2");
    // Chunk 5 is deleted, then chunk 9's write fails for good.
    let failed = second.reconcile_dropping(&[], &mut |_| {
        *state.swap_error.lock().unwrap() = Some(oss_blob::BlobError::Denied);
        true
    });
    assert!(failed.is_err());
    assert_eq!(summary(&state).1, vec![5, 9], "nothing cleared yet");
    *state.swap_error.lock().unwrap() = None;
    second.reconcile_dropping(&[], &mut |_| true).unwrap();
    assert!(read(&state).is_empty());
    assert_eq!(
        summary(&state).1,
        vec![9],
        "5 deleted and cleared; 9 emptied by e2"
    );
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_after_a_takeover_an_add_into_an_unmarked_chunk_reads_no_chunk() {
    let (state, first) = reconciled(&[]);
    drop(first);
    // A trusted start: no chunk read, so none cached.
    let mut second = claim(&state, "e2");
    second.reconcile(&[]).unwrap();
    let (reads, swaps, _) = state.calls();
    second.add(&in_chunk("u-new", 12, 0)).unwrap();
    let (r, s, _) = state.calls();
    assert_eq!(
        (r - reads, s - swaps),
        (1, 2),
        "the owner read, the bit's swap and the chunk's: no read of the chunk"
    );
    assert_eq!(summary(&state).1, vec![12]);
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_chunk_emptied_before_the_first_reconcile_gets_no_bit() {
    let (state, first) = reconciled(&[]);
    drop(first);
    let mut second = claim(&state, "e2");
    let name = in_chunk("u-x", 14, 0);
    second.add(&name).unwrap();
    second.remove(&name).unwrap();
    second.reconcile(&[]).unwrap();
    assert_eq!(
        summary(&state).1,
        Vec::<usize>::new(),
        "its own empty chunk"
    );
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_summary_register_too_long_to_be_one_is_read_whole_and_replaced() {
    let state = Counted::new();
    state.inner.create(&summary_key(), &[b'x'; 2000]).unwrap();
    let mut first = claim(&state, "e1");
    first.reconcile(&[]).unwrap();
    assert_eq!(summary(&state), ("e1".to_owned(), vec![]));
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_takeover_whose_answer_is_lost_is_not_sent_again() {
    let name = in_chunk("u-n", 2, 0);
    let (state, first) = reconciled(&[&name]);
    drop(first);
    let mut second = claim(&state, "e2");
    let (reads, swaps, _) = state.calls();
    state.lose_next.store(true, Ordering::Relaxed);
    second.reconcile(&[&name]).unwrap();
    let (r, s, _) = state.calls();
    assert_eq!(
        (r - reads, s - swaps),
        (2 + 1 + 1, 1 + 1),
        "the summary read twice, chunk 2 and the owner before its rewrite; the takeover and the rewrite"
    );
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_takeover_refused_for_good_is_sent_once() {
    let (state, first) = reconciled(&[]);
    drop(first);
    let mut second = claim(&state, "e2");
    let swaps = state.calls().1;
    *state.swap_error.lock().unwrap() = Some(oss_blob::BlobError::Denied);
    assert!(second.reconcile(&[]).is_err());
    assert_eq!(state.calls().1 - swaps, 1);
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_takeover_that_conflicts_while_this_process_owns_the_record_tries_again() {
    let (state, first) = reconciled(&[]);
    drop(first);
    let mut second = claim(&state, "e2");
    // The summary moves right after the takeover reads it.
    let value = encode_holdings_summary("e1", &[0; CHUNK_WORDS]);
    *state.rewrite_after_read.lock().unwrap() = Some((summary_key(), Some(value.into_bytes())));
    second.reconcile(&[]).unwrap();
    assert_eq!(summary(&state), ("e2".to_owned(), vec![]));
}

/// Overwrites the summary with `writer`'s, bits clear.
fn overwrite_summary(state: &Counted, writer: &str) {
    let mut buf = [0u8; 512];
    let at = state.inner.read(&summary_key(), &mut buf).unwrap().unwrap();
    state
        .inner
        .swap(
            &summary_key(),
            at.generation,
            encode_holdings_summary(writer, &[0; CHUNK_WORDS]).as_bytes(),
        )
        .unwrap();
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_mark_whose_answer_is_lost_reads_its_own_summary_back() {
    let (state, first) = reconciled(&[]);
    state.lose_next.store(true, Ordering::Relaxed);
    let name = in_chunk("u-m", 33, 0);
    first.add(&name).unwrap();
    assert_eq!(summary(&state).1, vec![33]);
    assert_eq!(read(&state), sorted(&[&name]));
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_mark_refused_for_good_is_sent_once_and_writes_no_chunk() {
    let (state, first) = reconciled(&[]);
    let swaps = state.calls().1;
    *state.swap_error.lock().unwrap() = Some(oss_blob::BlobError::Denied);
    assert!(first.add(&in_chunk("u-m", 33, 0)).is_err());
    assert_eq!(state.calls().1 - swaps, 1);
    *state.swap_error.lock().unwrap() = None;
    assert!(read(&state).is_empty());
}

// docs/specs/ebs-holdings AC-10
#[test]
fn ac10_a_mark_over_a_summary_another_process_wrote_fails_fenced() {
    let (state, first) = reconciled(&[]);
    overwrite_summary(&state, "e9");
    let late = first.add(&in_chunk("u-m", 33, 0));
    assert!(matches!(late, Err(HoldingsError::Fenced)), "{late:?}");
    assert!(read(&state).is_empty());
    assert_eq!(summary(&state), ("e9".to_owned(), vec![]));
}
