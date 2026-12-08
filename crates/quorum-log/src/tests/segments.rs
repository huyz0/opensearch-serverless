//! AC-8, AC-9: trim, segment deletion and compaction keep exactly what
//! they must, across a crash; bounds refuse without change.

use super::*;
use crate::disk::Disk;

const SMALL: u64 = 4096;

fn segments(d: &MemDisk) -> usize {
    d.names()
        .unwrap()
        .iter()
        .filter(|n| n.ends_with(".seg"))
        .count()
}

#[test]
fn trimmed_segments_are_deleted_and_floors_survive_a_full_trim() {
    let d = MemDisk::default();
    let r = replica(&d, SMALL);
    for o in 0..200u64 {
        let trim = o.saturating_sub(2);
        put_with(&r, "w", 1, 0, o, o.checked_sub(1), trim, &frame(1, o)).unwrap();
    }
    put_with(&r, "w", 1, 0, 199, Some(198), 199, &frame(1, 199)).unwrap();
    r.seal("w", 0).unwrap();
    assert!(
        segments(&d) <= 3,
        "dead segments are deleted, {} left",
        segments(&d)
    );
    drop(r);
    d.crash();
    let r = replica(&d, SMALL);
    assert_eq!(
        put(&r, "w", 0, 0, 0),
        Err(Refusal::Fenced {
            floor: Some(0),
            highest: Some(1)
        })
    );
    put(&r, "w", 1, 0, 200).unwrap();
    assert_eq!(r.seal("w", 1).unwrap().last, Some(200));
}

#[test]
fn compaction_moves_the_live_entries_of_a_mostly_dead_segment() {
    let d = MemDisk::default();
    let r = replica(&d, SMALL);
    // A writer whose entries are never trimmed, among one whose are.
    put(&r, "keep", 1, 0, 0).unwrap();
    for o in 0..300u64 {
        let trim = o.saturating_sub(1);
        put_with(&r, "w", 1, 0, o, o.checked_sub(1), trim, &frame(1, o)).unwrap();
    }
    put(&r, "keep", 1, 0, 1).unwrap();
    let names = d.names().unwrap();
    assert!(
        !names.contains(&crate::journal::segment_name(1)),
        "the keeper's first segment was compacted away: {names:?}"
    );
    drop(r);
    d.crash();
    let r = replica(&d, SMALL);
    r.seal("keep", 1).unwrap();
    assert_eq!(
        read(&r, "keep", 1, 0, 1).unwrap().0,
        vec![(0, frame(1, 0)), (1, frame(1, 1))]
    );
}

#[test]
fn a_crash_at_every_step_of_rolling_and_compaction_keeps_every_answer() {
    let d = MemDisk::default();
    let r = replica(&d, SMALL);
    let start = d.ops();
    run_mixed(&r);
    let total = d.ops().saturating_sub(start);
    drop(r);
    for k in 1..=total {
        let d = MemDisk::default();
        let r = replica(&d, SMALL);
        d.fail_from(d.ops().saturating_add(k));
        let answered = run_mixed(&r);
        drop(r);
        d.crash();
        let r = replica(&d, SMALL);
        check_mixed(&r, answered, k);
    }
}

/// Appends with trims for `w` and untrimmed for `keep`; the last answered
/// ordinal of each.
fn run_mixed(r: &QuorumReplica) -> (Option<u64>, Option<u64>) {
    let mut last = (None, None);
    for o in 0..60u64 {
        let trim = o.saturating_sub(1);
        if put_with(r, "w", 1, 0, o, o.checked_sub(1), trim, &frame(1, o)).is_ok() {
            last.0 = Some(o);
        }
        if o.wrapping_rem(20) == 0 && put(r, "keep", 1, 0, o.wrapping_div(20)).is_ok() {
            last.1 = Some(o.wrapping_div(20));
        }
    }
    last
}

fn check_mixed(r: &QuorumReplica, answered: (Option<u64>, Option<u64>), k: u64) {
    if let Some(w) = answered.0 {
        let sealed = r.seal("w", 1).unwrap();
        assert!(
            sealed.last >= Some(w),
            "crash at op {k}: w held {:?}, answered {w}",
            sealed.last
        );
        let (entries, _) = read(r, "w", 1, w, w).unwrap();
        assert_eq!(entries, vec![(w, frame(1, w))], "crash at op {k}");
    }
    if let Some(keep) = answered.1 {
        r.seal("keep", 1).unwrap();
        let (entries, _) = read(r, "keep", 1, 0, keep).unwrap();
        assert_eq!(
            entries.len() as u64,
            keep.saturating_add(1),
            "crash at op {k}"
        );
    }
}

#[test]
fn each_bound_refuses_without_change() {
    let (_d, r) = fresh();
    for e in 1..=crate::MAX_EPOCHS as u64 {
        put(&r, "w", e, 0, 0).unwrap();
    }
    let next = (crate::MAX_EPOCHS as u64).saturating_add(1);
    assert_eq!(put(&r, "w", next, 0, 0), Err(Refusal::Full));
    put(&r, "w", next.saturating_sub(1), 0, 1).unwrap();

    let (_d, r) = fresh();
    r.set_bounds(u64::MAX, 2);
    put(&r, "a", 1, 0, 0).unwrap();
    put(&r, "b", 1, 0, 0).unwrap();
    assert_eq!(put(&r, "a", 1, 0, 1), Err(Refusal::Full));
    assert_eq!(put(&r, "c", 1, 0, 0), Err(Refusal::Full));
    // A retry of a held entry still answers.
    put(&r, "a", 1, 0, 0).unwrap();

    let (_d, r) = fresh();
    r.set_bounds(0, usize::MAX);
    assert_eq!(put(&r, "a", 1, 0, 0), Err(Refusal::Full));
    r.seal("a", 1).unwrap();
}

#[test]
fn a_retry_answers_even_when_its_segment_is_compacted_away_meanwhile() {
    let d = MemDisk::default();
    let r = replica(&d, 2048);
    let mut o = 0u64;
    while segments(&d) < 3 {
        put(&r, "w", 1, 0, o).unwrap();
        o = o.saturating_add(1);
    }
    let last = o.saturating_sub(1);
    // The retry raises trim, so it stages a record and leads the group
    // whose maintenance compacts and deletes the segments behind it.
    put_with(
        &r,
        "w",
        1,
        0,
        last,
        last.checked_sub(1),
        last,
        &frame(1, last),
    )
    .unwrap();
}

/// A request run on its own thread.
type Call = Box<dyn FnOnce(&QuorumReplica) -> Result<(), Refusal> + Send>;

#[test]
fn a_retry_waiting_for_a_sync_keeps_its_segment() {
    use std::sync::Arc;
    let d = MemDisk::default();
    let r = Arc::new(replica(&d, SMALL));
    let mut o = 0u64;
    while segments(&d) < 3 {
        put(&r, "w", 1, 0, o).unwrap();
        o = o.saturating_add(1);
    }
    let wait_for = |n: u64| {
        while r.pending().1 < n {
            std::thread::yield_now();
        }
    };
    r.hold_leader_until(3);
    let spawn = |f: Call| {
        let r = Arc::clone(&r);
        std::thread::spawn(move || f(&r))
    };
    // Something staged, so the retry's compare waits for a sync.
    let other = spawn(Box::new(|r| put(r, "other", 1, 0, 0)));
    wait_for(1);
    let retry = spawn(Box::new(|r| put(r, "w", 1, 0, 3)));
    wait_for(2);
    // Trims everything before it: ordinal 3's segment holds nothing live.
    let next = o;
    let trim = spawn(Box::new(move |r| {
        put_with(
            r,
            "w",
            1,
            0,
            next,
            next.checked_sub(1),
            next,
            &frame(1, next),
        )
    }));
    for t in [other, retry, trim] {
        t.join().unwrap().unwrap();
    }
}
