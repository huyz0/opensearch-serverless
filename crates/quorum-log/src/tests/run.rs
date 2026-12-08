//! Runs of entries: one sync a run, the first refusal ending it with the
//! accepted prefix kept, recover runs, bounds, limits and stats.

use super::{MemDisk, QuorumReplica, Refusal, frame, fresh, put, read, replica};
use crate::replica::{Limits, MAX_RUN_BYTES, MAX_RUN_ENTRIES, Run, RunAnswer};

fn run<'a>(r: &QuorumReplica, epoch: u64, first: u64, frames: &'a [&'a [u8]]) -> Run<'a> {
    Run {
        writer: "w",
        epoch,
        incarnation: r.incarnation(),
        start: 0,
        first,
        lac: first.checked_sub(1),
        trim: 0,
        frames,
    }
}

fn frames(epoch: u64, from: u64, n: u64) -> Vec<Vec<u8>> {
    (from..from.saturating_add(n))
        .map(|o| frame(epoch, o))
        .collect()
}

fn refs(f: &[Vec<u8>]) -> Vec<&[u8]> {
    f.iter().map(Vec::as_slice).collect()
}

#[test]
fn a_run_of_entries_shares_one_group_and_one_sync() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    let before = (r.stats().groups, d.syncs());
    let f = frames(1, 1, 50);
    let answer = r.append_run(&run(&r, 1, 1, &refs(&f)));
    assert_eq!(
        answer,
        RunAnswer {
            through: Some(50),
            refusal: None
        }
    );
    let stats = r.stats();
    assert_eq!(stats.groups, before.0.saturating_add(1));
    assert_eq!(d.syncs(), before.1.saturating_add(1));
    assert_eq!(stats.entries, 51);
    assert_eq!(stats.live_entries, 51);
    assert_eq!(stats.writers, 1);
    assert!(stats.journal_bytes > 0 && stats.segments >= 1 && !stats.broken);
    r.seal("w", 1).unwrap();
    let (entries, _) = read(&r, "w", 1, 0, 50).unwrap();
    assert_eq!(entries.len(), 51);
    assert_eq!(entries.last().unwrap().1, frame(1, 50));
}

#[test]
fn the_first_refusal_ends_a_run_and_keeps_the_accepted_prefix() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 1, 0, 1).unwrap();
    put(&r, "w", 1, 0, 2).unwrap();
    // Ordinals 1..=2 are held with these bytes; 3 is new; 4 differs from
    // nothing yet, so a mismatch is planted at 2 in a second run.
    let f = frames(1, 1, 4);
    let answer = r.append_run(&run(&r, 1, 1, &refs(&f)));
    assert_eq!(answer.through, Some(4));
    let mut bad = frames(1, 5, 3);
    bad[1] = b"other".to_vec();
    put(&r, "w", 1, 0, 5).unwrap();
    put(&r, "w", 1, 0, 6).unwrap();
    let answer = r.append_run(&run(&r, 1, 5, &refs(&bad)));
    assert_eq!(
        answer,
        RunAnswer {
            through: Some(5),
            refusal: Some(Refusal::Mismatch)
        }
    );
    // A run past a hole is a gap, with nothing accepted.
    let f = frames(1, 9, 2);
    let answer = r.append_run(&run(&r, 1, 9, &refs(&f)));
    assert_eq!(answer.through, None);
    assert_eq!(answer.refusal, Some(Refusal::Gap { last: Some(6) }));
    drop(r);
    d.crash();
    let r = replica(&d, 1 << 20);
    r.seal("w", 1).unwrap();
    let (entries, _) = read(&r, "w", 1, 0, 6).unwrap();
    assert_eq!(entries.len(), 7);
}

#[test]
fn a_recover_run_fills_a_sealed_epoch_with_one_sync() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    r.seal("w", 1).unwrap();
    let f = frames(1, 0, 6);
    let mut rec = run(&r, 1, 0, &[]);
    let fr = refs(&f);
    rec.frames = &fr;
    rec.lac = Some(99);
    let syncs = d.syncs();
    assert_eq!(r.recover_run(&rec).through, Some(5));
    assert_eq!(d.syncs(), syncs.saturating_add(1));
    let (entries, _) = read(&r, "w", 1, 0, 5).unwrap();
    assert_eq!(entries.len(), 6);
    // A recover raises no last add confirmed, whatever the run carries.
    assert_eq!(r.seal("w", 1).unwrap().lac, None);
    drop(r);
    d.crash();
    let r = replica(&d, 1 << 20);
    assert_eq!(r.seal("w", 1).unwrap().lac, None);
    // On an open epoch a recover run is refused.
    let f = frames(2, 0, 1);
    let fr = refs(&f);
    let mut open = run(&r, 2, 0, &fr);
    open.lac = None;
    put(&r, "w", 2, 0, 0).unwrap();
    assert_eq!(r.recover_run(&open).refusal, Some(Refusal::NotSealed));
}

#[test]
fn runs_out_of_bounds_are_invalid_and_a_wiped_incarnation_is_refused() {
    let (_d, r) = fresh();
    let invalid = Some(Refusal::Invalid);
    assert_eq!(r.append_run(&run(&r, 1, 0, &[])).refusal, invalid);
    let many = vec![&b"x"[..]; MAX_RUN_ENTRIES.saturating_add(1)];
    assert_eq!(r.append_run(&run(&r, 1, 0, &many)).refusal, invalid);
    let half = vec![0u8; MAX_RUN_BYTES / 2 + 1];
    let big = [&half[..], &half[..]];
    assert_eq!(r.append_run(&run(&r, 1, 0, &big)).refusal, invalid);
    let two = [&b"a"[..], &b"b"[..]];
    assert_eq!(
        r.append_run(&run(&r, 1, crate::MAX_NUMBER, &two)).refusal,
        invalid
    );
    let mut wiped = run(&r, 1, 0, &two);
    wiped.incarnation = [0; 16];
    assert_eq!(
        r.append_run(&wiped).refusal,
        Some(Refusal::WrongIncarnation)
    );
    assert_eq!(r.stats().entries, 0);
}

#[test]
fn the_journal_limit_answers_full() {
    let disk = MemDisk::default();
    let r = QuorumReplica::open_with(
        Box::new(disk.clone()),
        Limits {
            journal_bytes: 64 << 10,
        },
    )
    .unwrap();
    let block = vec![7u8; 16 << 10];
    let f: Vec<&[u8]> = vec![&block[..]; 8];
    let answer = r.append_run(&run(&r, 1, 0, &f));
    let Some(through) = answer.through.filter(|t| *t < 7) else {
        panic!("{answer:?}");
    };
    assert_eq!(answer.refusal, Some(Refusal::Full));
    // The entries staged before the refusal were synced before the answer:
    // a crash right after keeps every one.
    drop(r);
    disk.crash();
    let r = replica(&disk, 1 << 20);
    r.seal("w", 1).unwrap();
    let (entries, _) = read(&r, "w", 1, 0, 7).unwrap();
    assert_eq!(entries.len() as u64, through.saturating_add(1));
}

#[test]
fn a_seal_answers_the_epochs_start_and_trim() {
    let (_d, r) = fresh();
    put(&r, "w", 1, 3, 3).unwrap();
    put(&r, "w", 1, 3, 4).unwrap();
    super::put_with(&r, "w", 1, 3, 5, Some(4), 4, &frame(1, 5)).unwrap();
    let sealed = r.seal("w", 1).unwrap();
    assert_eq!(
        (sealed.start, sealed.trim, sealed.last),
        (Some(3), 4, Some(5))
    );
    let other = r.seal("w", 2).unwrap();
    assert_eq!((other.start, other.trim, other.last), (None, 0, None));
}
