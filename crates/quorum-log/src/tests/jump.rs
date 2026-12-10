//! A recover run that jumps over published entries (docs/specs/ebs-quorum-wedge
//! AC-1, AC-2): accepted above the replica's last entry only on a sealed
//! epoch and only when it starts at the trim it carries; the trim kept
//! through a crash and a reopen.

use super::{MemDisk, QuorumReplica, Refusal, fresh, put, read, replica};
use crate::replica::Run;

fn jump<'a>(r: &QuorumReplica, first: u64, trim: u64, frames: &'a [&'a [u8]]) -> Run<'a> {
    Run {
        writer: "w",
        epoch: 1,
        incarnation: r.incarnation(),
        start: 0,
        first,
        lac: None,
        trim,
        frames,
    }
}

/// A replica holding entries 0 and 1 of epoch 1, sealed.
fn lagging() -> (MemDisk, QuorumReplica) {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 1, 0, 1).unwrap();
    r.seal("w", 1).unwrap();
    (d, r)
}

#[test]
fn a_recover_run_starting_at_its_trim_jumps_over_the_published_gap() {
    let (_d, r) = lagging();
    let f = [&b"e3"[..], &b"e4"[..]];
    let answer = r.recover_run(&jump(&r, 3, 3, &f));
    assert_eq!((answer.through, answer.refusal), (Some(4), None));
    let sealed = r.seal("w", 1).unwrap();
    assert_eq!((sealed.last, sealed.trim), (Some(4), 3));
    // Below the new trim: published, so trimmed, not lacking.
    assert_eq!(read(&r, "w", 1, 1, 4), Err(Refusal::Trimmed { trim: 3 }));
    let (entries, _) = read(&r, "w", 1, 3, 4).unwrap();
    assert_eq!(entries, vec![(3, b"e3".to_vec()), (4, b"e4".to_vec())]);
    // The entries below the trim are dropped.
    assert_eq!(r.stats().live_entries, 2);
}

#[test]
fn a_jump_is_refused_unless_it_starts_at_its_trim_or_when_not_sealed() {
    let (_d, r) = lagging();
    let f = [&b"e3"[..]];
    // A gap without a trim covering it.
    assert_eq!(
        r.recover_run(&jump(&r, 3, 0, &f)).refusal,
        Some(Refusal::Gap { last: Some(1) })
    );
    // A trim not at the run's first entry.
    assert_eq!(
        r.recover_run(&jump(&r, 3, 2, &f)).refusal,
        Some(Refusal::Gap { last: Some(1) })
    );
    // A trim past the run's first entry would drop what the run holds.
    assert_eq!(
        r.recover_run(&jump(&r, 3, 4, &f)).refusal,
        Some(Refusal::Invalid)
    );
    // An open epoch takes no recover at all.
    put(&r, "w", 2, 0, 0).unwrap();
    let mut open = jump(&r, 3, 3, &f);
    open.epoch = 2;
    assert_eq!(r.recover_run(&open).refusal, Some(Refusal::NotSealed));
    // Nothing changed in the sealed epoch.
    assert_eq!(r.seal("w", 1).unwrap().last, Some(1));
}

#[test]
fn a_jump_survives_a_crash_and_a_reopen() {
    let (d, r) = lagging();
    let f = [&b"e3"[..]];
    assert_eq!(r.recover_run(&jump(&r, 3, 3, &f)).through, Some(3));
    drop(r);
    d.crash();
    let r = replica(&d, 1 << 20);
    let sealed = r.seal("w", 1).unwrap();
    assert_eq!((sealed.last, sealed.trim), (Some(3), 3));
    assert_eq!(read(&r, "w", 1, 1, 3), Err(Refusal::Trimmed { trim: 3 }));
    assert_eq!(read(&r, "w", 1, 3, 3).unwrap().0, vec![(3, b"e3".to_vec())]);
}

#[test]
fn a_jump_survives_segment_rolls_and_compaction() {
    // Small segments: the entries before the jump and after it are spread
    // over several, and dead ones compacted or deleted.
    let d = MemDisk::default();
    let r = replica(&d, 512);
    for o in 0..20 {
        put(&r, "w", 1, 0, o).unwrap();
    }
    r.seal("w", 1).unwrap();
    let f: Vec<Vec<u8>> = (30..40).map(|o| format!("e{o}").into_bytes()).collect();
    let refs: Vec<&[u8]> = f.iter().map(Vec::as_slice).collect();
    assert_eq!(r.recover_run(&jump(&r, 30, 30, &refs)).through, Some(39));
    let with_jump = segments(&d);
    // More traffic in another epoch rolls and compacts segments.
    for o in 0..40 {
        put(&r, "w", 2, 0, o).unwrap();
    }
    let after = segments(&d);
    // Every segment that held the jump is gone: its entries were moved.
    assert!(
        with_jump.iter().all(|n| !after.contains(n)),
        "{with_jump:?} -> {after:?}"
    );
    drop(r);
    d.crash();
    let r = replica(&d, 512);
    let sealed = r.seal("w", 1).unwrap();
    assert_eq!((sealed.last, sealed.trim), (Some(39), 30));
    let (entries, _) = read(&r, "w", 1, 30, 39).unwrap();
    assert_eq!(entries.len(), 10);
    assert_eq!(entries.first().unwrap().1, b"e30".to_vec());
}

#[test]
fn a_torn_jump_record_leaves_the_epoch_as_before_the_jump() {
    let (d, r) = lagging();
    let f = [&b"e3"[..]];
    assert_eq!(r.recover_run(&jump(&r, 3, 3, &f)).through, Some(3));
    drop(r);
    let seg = newest_segment(&d);
    d.with_file(&seg, |bytes| {
        let cut = bytes.len().saturating_sub(3);
        bytes.truncate(cut);
    });
    let r = QuorumReplica::open_segments(Box::new(d.clone()), 1 << 20).unwrap();
    let sealed = r.seal("w", 1).unwrap();
    assert_eq!((sealed.last, sealed.trim), (Some(1), 0));
    assert_eq!(read(&r, "w", 1, 0, 1).unwrap().0.len(), 2);
}

#[test]
fn a_recover_into_an_empty_epoch_keeps_the_trim_it_carries() {
    let (_d, r) = fresh();
    // The replica sealed the epoch without holding any of it.
    r.seal("w", 1).unwrap();
    let f = [&b"e3"[..]];
    let mut run = jump(&r, 3, 3, &f);
    run.start = 3;
    assert_eq!(r.recover_run(&run).through, Some(3));
    assert_eq!(read(&r, "w", 1, 1, 3), Err(Refusal::Trimmed { trim: 3 }));
}

fn newest_segment(disk: &MemDisk) -> String {
    segments(disk).pop().unwrap()
}

fn segments(disk: &MemDisk) -> Vec<String> {
    use crate::disk::Disk;
    let mut names: Vec<_> = disk
        .names()
        .unwrap()
        .into_iter()
        .filter(|n| n.ends_with(".seg"))
        .collect();
    names.sort();
    names
}

#[test]
fn a_jump_over_a_long_gap_lays_no_slot_for_the_gap() {
    let (_d, r) = lagging();
    let far = 1u64 << 26;
    let f = [&b"far"[..]];
    let began = std::time::Instant::now();
    assert_eq!(r.recover_run(&jump(&r, far, far, &f)).through, Some(far));
    let took = began.elapsed();
    assert!(took < std::time::Duration::from_secs(1), "{took:?}");
    assert_eq!(r.stats().live_entries, 1);
    assert_eq!(read(&r, "w", 1, far, far).unwrap().0.len(), 1);
}
