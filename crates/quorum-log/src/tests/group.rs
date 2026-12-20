//! AC-6: group commit, and a failed fsync.

use std::sync::Arc;

use super::*;

/// Lets a held leader go after two seconds, so a caller that never waits
/// (a planted fault) fails an assertion instead of hanging the test.
fn release_later(r: &Arc<QuorumReplica>) {
    let r = Arc::clone(r);
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_secs(2));
        r.hold_leader_until(0);
    });
}

#[test]
fn appends_staged_together_share_one_fsync() {
    let (d, r) = fresh();
    let r = Arc::new(r);
    let n = 8u64;
    r.hold_leader_until(n);
    release_later(&r);
    let before = d.syncs();
    let threads: Vec<_> = (0..n)
        .map(|i| {
            let r = Arc::clone(&r);
            std::thread::spawn(move || put(&r, &format!("w{i}"), 1, 0, 0))
        })
        .collect();
    for t in threads {
        t.join().unwrap().unwrap();
    }
    r.hold_leader_until(0);
    assert_eq!(d.syncs().saturating_sub(before), 1);
}

#[test]
fn a_failed_fsync_answers_broken_until_reopened() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    // The group's write, then its fsync: the fsync fails.
    d.fail_next(2);
    assert_eq!(put(&r, "w", 1, 0, 1), Err(Refusal::Broken));
    assert_eq!(put(&r, "w", 1, 0, 2), Err(Refusal::Broken));
    assert_eq!(r.seal("w", 1), Err(Refusal::Broken));
    assert_eq!(read(&r, "w", 1, 0, 0), Err(Refusal::Broken));
    drop(r);
    d.crash();
    let r = replica(&d, 1 << 20);
    assert_eq!(r.seal("w", 1).unwrap().last, Some(0));
}

#[test]
fn an_answer_that_writes_nothing_waits_for_the_group_before_it() {
    let (d, r) = fresh();
    let r = Arc::new(r);
    put(&r, "w", 1, 0, 0).unwrap();
    // Two callers: an append that stages a record, then its retry, which
    // writes nothing; the leader is held until both are in, and its fsync
    // fails. The retry must not have been answered as held.
    r.hold_leader_until(2);
    d.fail_next(2);
    release_later(&r);
    let first = {
        let r = Arc::clone(&r);
        std::thread::spawn(move || put(&r, "w", 1, 0, 1))
    };
    let retry = {
        let r = Arc::clone(&r);
        std::thread::spawn(move || put(&r, "w", 1, 0, 1))
    };
    assert_eq!(first.join().unwrap(), Err(Refusal::Broken));
    assert_eq!(retry.join().unwrap(), Err(Refusal::Broken));
    drop(r);
    d.crash();
    let r = replica(&d, 1 << 20);
    assert_eq!(r.seal("w", 1).unwrap().last, Some(0));
}

/// Two callers decided against unsynced state, then the fsync fails:
/// `second` decided after `first` staged (the leader is held until both
/// wait), and must get `Broken`, not an answer read from the lost record.
fn second_waits_for_the_first(
    first: impl FnOnce(&QuorumReplica) -> Result<(), Refusal> + Send + 'static,
    second: impl FnOnce(&QuorumReplica) -> Result<(), Refusal> + Send + 'static,
) {
    let (d, r) = fresh();
    let r = Arc::new(r);
    put(&r, "w", 1, 0, 0).unwrap();
    r.hold_leader_until(2);
    d.fail_next(2);
    release_later(&r);
    let a = {
        let r = Arc::clone(&r);
        std::thread::spawn(move || first(&r))
    };
    // The first caller is waiting, its record staged, before the second
    // decides.
    while r.pending().0 == 0 {
        std::thread::yield_now();
    }
    let b = {
        let r = Arc::clone(&r);
        std::thread::spawn(move || second(&r))
    };
    assert_eq!(a.join().unwrap(), Err(Refusal::Broken));
    assert_eq!(b.join().unwrap(), Err(Refusal::Broken));
}

#[test]
fn a_refusal_waits_for_the_record_it_was_decided_from() {
    // Ordinal 3 is a gap only because of the staged ordinal 1.
    second_waits_for_the_first(|r| put(r, "w", 1, 0, 1), |r| put(r, "w", 1, 0, 3));
}

#[test]
fn a_repeat_seal_waits_for_the_first_seals_record() {
    second_waits_for_the_first(|r| r.seal("w", 1).map(drop), |r| r.seal("w", 1).map(drop));
}

#[test]
fn the_staging_cap_holds_with_many_callers() {
    let (_d, r) = fresh();
    let r = Arc::new(r);
    let frame = vec![3u8; 4096];
    r.staging(Some(10_000));
    r.hold_leader_until(3);
    release_later(&r);
    let threads: Vec<_> = (0..6)
        .map(|i| {
            let r = Arc::clone(&r);
            let frame = frame.clone();
            std::thread::spawn(move || put_with(&r, &format!("w{i}"), 1, 0, 0, None, 0, &frame))
        })
        .collect();
    for t in threads {
        t.join().unwrap().unwrap();
    }
    let peak = r.staging(None);
    assert!(peak > 0 && peak <= 10_000, "peak staged {peak}");
}

#[test]
fn a_failed_fsync_leaves_nothing_a_reopen_without_a_reboot_reads() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    d.fail_next(2);
    assert_eq!(put(&r, "w", 1, 0, 1), Err(Refusal::Broken));
    drop(r);
    // No crash: the page cache would still hold the failed group.
    let r = replica(&d, 1 << 20);
    assert_eq!(r.seal("w", 1).unwrap().last, Some(0));
}
