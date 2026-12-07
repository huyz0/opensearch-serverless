//! docs/specs/ebs-copy-confirm AC-9, AC-11 and AC-12: group commit,
//! names refused before a copy, and record errors.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use oss_blob::{BlobError, StateStore};
use oss_cluster::holdings::{HoldingsError, HoldingsResult, chunk_of};
use oss_format::holdings_chunk_key;
use oss_transport::actions::copy_confirm::{CopyConfirmRequest, CopyConfirmResponse, Refusal};

use super::{GroupRecord, ask, fixture, recorded, refused};

/// `record.add(name)` on its own thread, or `None` when it has not
/// returned within five seconds.
fn add_within(record: &Arc<GroupRecord>, name: &str) -> Option<HoldingsResult<bool>> {
    let (send, answer) = mpsc::sync_channel(1);
    let record = Arc::clone(record);
    let name = name.to_owned();
    thread::spawn(move || send.send(record.add(&name)));
    answer.recv_timeout(Duration::from_secs(5)).ok()
}

/// Names in the chunk of `first`, `first` excluded.
fn chunk_mates(first: &str, count: usize) -> Vec<String> {
    (1..100_000)
        .map(|i| format!("uuid/{i}"))
        .filter(|n| n != first && chunk_of(n) == chunk_of(first))
        .take(count)
        .collect()
}

// docs/specs/ebs-copy-confirm AC-9
#[test]
fn ac9_concurrent_adds_share_one_write_and_each_gets_its_result() {
    let f = fixture();
    let first = "uuid/0";
    let rest = chunk_mates(first, 4);
    assert_eq!(rest.len(), 4);
    let before = f.state.swaps.load(Ordering::Relaxed);
    let reads = f.state.reads.load(Ordering::Relaxed);
    f.state.hold_next.store(true, Ordering::Relaxed);
    let leader = {
        let record = Arc::clone(&f.record);
        thread::spawn(move || record.add(first))
    };
    f.state.wait_held();
    let followers: Vec<_> = rest
        .iter()
        .cloned()
        .map(|name| {
            let record = Arc::clone(&f.record);
            thread::spawn(move || record.add(&name))
        })
        .collect();
    // Every follower has queued before the held write is let go.
    while f.record.pending_len() < rest.len() {
        thread::yield_now();
    }
    assert!(
        matches!(
            add_within(&f.record, "bad\nname"),
            Some(Err(HoldingsError::Refused(_)))
        ),
        "a bad name is refused alone, without waiting for the held batch"
    );
    f.state.release();
    assert_eq!(leader.join().unwrap(), Ok(true));
    for follower in followers {
        assert_eq!(follower.join().unwrap(), Ok(true));
    }
    let mut all = rest.clone();
    all.push(first.to_owned());
    all.sort();
    assert_eq!(recorded(&f.state), all);
    assert_eq!(
        f.state.swaps.load(Ordering::Relaxed).saturating_sub(before),
        2,
        "the first add, then one write for the four that queued behind it"
    );
    assert_eq!(
        f.state.reads.load(Ordering::Relaxed).saturating_sub(reads),
        3,
        "the leader's write reads the owner of a chunk new to it, then one owner read a batch"
    );
    assert!(f.record.is_settled(), "nothing left behind");
}

// docs/specs/ebs-copy-confirm AC-9
#[test]
fn ac9_a_batch_error_reaches_its_own_callers_only() {
    let f = fixture();
    let first = "uuid/0";
    let rest = chunk_mates(first, 3);
    f.state.hold_next.store(true, Ordering::Relaxed);
    let leader = {
        let record = Arc::clone(&f.record);
        thread::spawn(move || record.add(first))
    };
    f.state.wait_held();
    let followers: Vec<_> = rest
        .iter()
        .cloned()
        .map(|name| {
            let record = Arc::clone(&f.record);
            thread::spawn(move || record.add(&name))
        })
        .collect();
    while f.record.pending_len() < rest.len() {
        thread::yield_now();
    }
    *f.state.fail_swaps.lock().unwrap() = Some(BlobError::Denied);
    f.state.release();
    assert_eq!(leader.join().unwrap(), Ok(true), "the held batch wrote");
    for follower in followers {
        assert_eq!(
            follower.join().unwrap(),
            Err(HoldingsError::Store(BlobError::Denied)),
            "the next batch failed, for each of its callers"
        );
    }
    assert_eq!(recorded(&f.state), [first]);
    assert!(f.record.is_settled());
}

// docs/specs/ebs-copy-confirm AC-9
#[test]
fn ac9_a_leader_that_panics_strands_no_caller() {
    let f = fixture();
    f.state.panic_next.store(true, Ordering::Relaxed);
    let leader = {
        let record = Arc::clone(&f.record);
        thread::spawn(move || record.add("uuid/1"))
    };
    assert!(leader.join().is_err(), "the planted panic");
    assert!(f.record.is_settled(), "its batch is filed and nobody leads");
    assert_eq!(add_within(&f.record, "uuid/2"), Some(Ok(true)));
    assert_eq!(recorded(&f.state), ["uuid/2"]);
}

// docs/specs/ebs-copy-confirm AC-11
#[test]
fn ac11_a_name_the_record_cannot_hold_is_refused_before_any_copy() {
    let f = fixture();
    for uuid in ["", "a/b", "bad\nuuid"] {
        let request = CopyConfirmRequest {
            index_uuid: uuid.to_owned(),
            ..ask(1)
        };
        assert_eq!(
            f.holder.confirm(&request),
            refused(Refusal::CopyFailed),
            "{uuid:?}"
        );
    }
    let over = CopyConfirmRequest {
        base: Some((1, 1)),
        ..ask(1)
    };
    assert_eq!(
        f.holder.confirm(&over),
        refused(Refusal::NeedWhole),
        "an increment"
    );
    assert!(f.copier.asked.lock().unwrap().is_empty());
    assert!(recorded(&f.state).is_empty());
}

// docs/specs/ebs-copy-confirm AC-12
#[test]
fn ac12_record_errors_are_refused_by_whether_asking_again_can_help() {
    let f = fixture();
    *f.state.fail_swaps.lock().unwrap() = Some(BlobError::Denied);
    assert_eq!(
        f.holder.confirm(&ask(1)),
        refused(Refusal::Busy),
        "a failed write"
    );
    *f.state.fail_swaps.lock().unwrap() = None;
    // The chunk is ours already, so the write reads no owner; then the
    // owner read after it fails.
    let held = "uuid/2";
    let mate = chunk_mates(held, 1).remove(0);
    assert!(matches!(
        f.holder.confirm(&ask(mate[5..].parse().unwrap())),
        CopyConfirmResponse::Confirmed { .. }
    ));
    let state = Arc::clone(&f.state);
    *f.copier.during.lock().unwrap() = Some(Box::new(move || {
        *state.fail_reads.lock().unwrap() = Some(BlobError::Denied);
    }));
    assert_eq!(
        f.holder.confirm(&ask(2)),
        refused(Refusal::Busy),
        "a failed owner read after the write"
    );
    *f.state.fail_reads.lock().unwrap() = None;
    assert!(
        recorded(&f.state).contains(&held.to_owned()),
        "written before the read failed"
    );
    // A chunk that does not decode does not clear by asking again.
    let corrupt = "uuid/3";
    let key = holdings_chunk_key("b/", "node-1", chunk_of(corrupt)).unwrap();
    let fresh = chunk_mates(corrupt, 1).remove(0);
    f.state.inner.create(&key, b"not a chunk").unwrap();
    assert_eq!(
        f.holder.confirm(&ask(fresh[5..].parse().unwrap())),
        refused(Refusal::NoRoom)
    );
}
