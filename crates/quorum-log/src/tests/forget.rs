//! Forgetting epochs the register dropped (`docs/specs/ebs-quorum-upkeep`
//! AC-3, replica side): entries go, the epoch is fenced, and neither a
//! crash nor compaction of the record's segment brings it back.

use super::*;
use crate::disk::Disk;
use crate::journal::segment_seq;

fn seqs(d: &MemDisk) -> Vec<u64> {
    let mut seqs: Vec<u64> = d
        .names()
        .unwrap()
        .iter()
        .filter_map(|n| segment_seq(n))
        .collect();
    seqs.sort_unstable();
    seqs
}

fn held(r: &QuorumReplica, writer: &str) -> Vec<u64> {
    r.held_epochs()
        .into_iter()
        .find(|h| &*h.writer == writer)
        .map_or_else(Vec::new, |h| h.epochs)
}

fn fenced(r: &QuorumReplica, writer: &str, epoch: u64) {
    assert!(
        matches!(put(r, writer, epoch, 0, 0), Err(Refusal::Fenced { .. })),
        "append to forgotten epoch {epoch}"
    );
    assert!(
        matches!(
            recover(r, writer, epoch, 0, 0, &frame(epoch, 0)),
            Err(Refusal::Fenced { .. })
        ),
        "recover to forgotten epoch {epoch}"
    );
}

#[test]
fn a_forgotten_epoch_goes_with_its_entries_and_is_never_re_created() {
    let (_d, r) = fresh();
    for o in 0..4 {
        put(&r, "w", 1, 0, o).unwrap();
    }
    for o in 0..2 {
        put(&r, "w", 2, 0, o).unwrap();
    }
    put(&r, "w", 3, 0, 0).unwrap();
    assert_eq!(r.stats().live_entries, 7);
    // Epoch 1 is not sealed here: a replica outside the seal quorum
    // drops it too. Epoch 3 is above the register floor: kept.
    assert_eq!(r.forget("w", 2, &[2]), Ok(1));
    assert_eq!(held(&r, "w"), vec![2, 3]);
    assert_eq!(r.stats().live_entries, 3);
    r.seal("w", 2).unwrap();
    fenced(&r, "w", 1);
    assert_eq!(read(&r, "w", 1, 0, 3), Ok((vec![], ReadEnd::Lacks(0))));
    assert_eq!(read(&r, "w", 2, 0, 1).unwrap().0.len(), 2);
    // Done once: nothing more to drop.
    assert_eq!(r.forget("w", 2, &[2]), Ok(0));
    assert_eq!(r.forget("w", 3, &[]), Ok(2));
    assert_eq!(held(&r, "w"), Vec::<u64>::new());
    assert_eq!(r.stats().live_entries, 0);
}

#[test]
fn only_held_epochs_at_or_below_the_floor_and_unlisted_are_dropped() {
    let (_d, r) = fresh();
    for e in [2, 4, 6] {
        put(&r, "w", e, 0, 0).unwrap();
    }
    assert_eq!(r.forget("w", 1, &[]), Ok(0));
    assert_eq!(r.forget("w", 5, &[2]), Ok(1));
    assert_eq!(r.forget("w", 5, &[2]), Ok(0));
    assert_eq!(held(&r, "w"), vec![2, 6]);
    // Listed epoch 2 lies below the forgotten one and is still served.
    r.seal("w", 6).unwrap();
    recover(&r, "w", 2, 0, 1, &frame(2, 1)).unwrap();
    assert_eq!(read(&r, "w", 2, 0, 1).unwrap().0.len(), 2);
    assert_eq!(r.forget("nobody", 9, &[]), Ok(0));
    assert_eq!(r.forget("", 9, &[]), Err(Refusal::Invalid));
    assert_eq!(
        r.forget("w", crate::MAX_NUMBER.saturating_add(1), &[]),
        Err(Refusal::Invalid)
    );
}

#[test]
fn a_writers_fencing_state_outlives_all_its_epochs_across_a_crash() {
    let d = MemDisk::default();
    let r = replica(&d, 1 << 20);
    put(&r, "w", 1, 0, 0).unwrap();
    r.seal("w", 1).unwrap();
    assert_eq!(r.forget("w", 1, &[]), Ok(1));
    drop(r);
    d.crash();
    let r = replica(&d, 1 << 20);
    assert!(r.held_epochs().is_empty());
    assert_eq!(
        put(&r, "w", 1, 0, 0),
        Err(Refusal::Fenced {
            floor: Some(1),
            highest: Some(1)
        })
    );
    put(&r, "w", 2, 0, 0).unwrap();
}

#[test]
fn a_forget_whose_segment_was_compacted_away_is_not_undone_by_older_segments() {
    let d = MemDisk::default();
    let r = replica(&d, 4096);
    // Segment 1 holds epoch 1 of `w` beside a larger untrimmed run, so it
    // stays live (and on disk) once epoch 1 is forgotten.
    let big = vec![7u8; 600];
    for o in 0..4u64 {
        put(&r, "w", 1, 0, o).unwrap();
        put_with(&r, "keep", 1, 0, o, o.checked_sub(1), 0, &big).unwrap();
    }
    put(&r, "w", 2, 0, 0).unwrap();
    r.seal("w", 1).unwrap();
    // Trimmed appends roll to a segment of their own, which then holds
    // the forget, and roll on until compaction and deletion take it away.
    let mut o = 0u64;
    let mut trimmed = |r: &QuorumReplica| {
        let trim = o.saturating_sub(1);
        put_with(r, "t", 1, 0, o, o.checked_sub(1), trim, &frame(1, o)).unwrap();
        o = o.saturating_add(1);
        assert!(o < 10_000, "the forget's segment was never let go");
    };
    while seqs(&d).len() < 2 {
        trimmed(&r);
    }
    let before = *seqs(&d).last().unwrap();
    assert!(before > 1);
    assert_eq!(r.forget("w", 2, &[2]), Ok(1));
    while seqs(&d).contains(&before) {
        trimmed(&r);
    }
    assert!(
        seqs(&d).contains(&1),
        "segment 1 still holds epoch 1's bytes: {:?}",
        seqs(&d)
    );
    drop(r);
    d.crash();
    let r = replica(&d, 4096);
    assert_eq!(held(&r, "w"), vec![2]);
    assert_eq!(held(&r, "keep"), vec![1]);
    fenced(&r, "w", 1);
    r.seal("keep", 1).unwrap();
    assert_eq!(read(&r, "keep", 1, 0, 3).unwrap().0.len(), 4);
}

#[test]
fn a_writer_is_stale_once_it_holds_a_sealed_or_a_second_epoch() {
    let (_d, r) = fresh();
    put(&r, "live", 1, 0, 0).unwrap();
    put(&r, "two", 1, 0, 0).unwrap();
    put(&r, "two", 2, 0, 0).unwrap();
    put(&r, "closed", 1, 0, 0).unwrap();
    r.seal("closed", 1).unwrap();
    r.seal("sealonly", 5).unwrap();
    let held = r.held_epochs();
    let names: Vec<(&str, bool)> = held.iter().map(|h| (&*h.writer, h.stale())).collect();
    assert_eq!(
        names,
        vec![("closed", true), ("live", false), ("two", true)]
    );
}

#[test]
fn a_listed_epoch_never_held_here_is_still_recovered_and_unlisted_ones_are_refused() {
    let (_d, r) = fresh();
    put(&r, "w", 3, 0, 0).unwrap();
    // Epochs 1 and 2 were never held here; the register lists 1 and 3.
    assert_eq!(r.forget("w", 3, &[1, 3]), Ok(0));
    r.seal("w", 3).unwrap();
    recover(&r, "w", 1, 0, 0, &frame(1, 0)).unwrap();
    assert!(matches!(
        recover(&r, "w", 2, 0, 0, &frame(2, 0)),
        Err(Refusal::Fenced { .. })
    ));
    assert_eq!(held(&r, "w"), vec![1, 3]);
}

#[test]
fn a_zombie_append_to_a_forgotten_live_epoch_is_refused() {
    let (_d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 2, 0, 0).unwrap();
    assert_eq!(r.forget("w", 2, &[]), Ok(2));
    // Neither the seal floor (none) nor the highest epoch (2) fences it.
    assert!(matches!(put(&r, "w", 2, 0, 1), Err(Refusal::Fenced { .. })));
    assert!(matches!(put(&r, "w", 2, 0, 0), Err(Refusal::Fenced { .. })));
    put(&r, "w", 3, 0, 0).unwrap();
}

#[test]
fn an_older_register_read_changes_nothing() {
    let (_d, r) = fresh();
    put(&r, "w", 4, 0, 0).unwrap();
    put(&r, "w", 5, 0, 0).unwrap();
    assert_eq!(r.forget("w", 5, &[4, 5]), Ok(0));
    assert_eq!(r.forget("w", 4, &[]), Ok(0));
    assert_eq!(held(&r, "w"), vec![4, 5]);
    put(&r, "w", 5, 0, 1).unwrap();
}

#[test]
fn writers_whose_epochs_were_all_forgotten_still_count_toward_the_writer_bound() {
    let d = MemDisk::default();
    let r = replica(&d, 1 << 20);
    for n in 0..crate::MAX_WRITERS {
        let name = format!("w{n}");
        put(&r, &name, 1, 0, 0).unwrap();
        assert_eq!(r.forget(&name, 1, &[]), Ok(1));
    }
    assert_eq!(put(&r, "new", 1, 0, 0), Err(Refusal::Full));
    drop(r);
    d.crash();
    let r = replica(&d, 1 << 20);
    assert_eq!(put(&r, "new", 1, 0, 0), Err(Refusal::Full));
    // A known writer still appends at a new epoch, and a takeover can
    // still seal a writer never seen here.
    put(&r, "w0", 2, 0, 0).unwrap();
    r.seal("other", 1).unwrap();
}

#[test]
fn more_listed_epochs_than_a_register_holds_are_refused() {
    let (_d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    let listed: Vec<u64> = (0..=crate::MAX_LISTED as u64).collect();
    assert_eq!(r.forget("w", 100, &listed), Err(Refusal::Invalid));
    assert_eq!(held(&r, "w"), vec![1]);
}

#[test]
fn a_stale_read_at_the_same_floor_never_lists_a_dropped_epoch_back() {
    let (_d, r) = fresh();
    put(&r, "w", 2, 0, 0).unwrap();
    put(&r, "w", 5, 0, 0).unwrap();
    assert_eq!(r.forget("w", 5, &[2, 5]), Ok(0));
    assert_eq!(r.forget("w", 5, &[5]), Ok(1));
    assert_eq!(r.forget("w", 5, &[2, 5]), Ok(0));
    r.seal("w", 5).unwrap();
    assert!(matches!(
        recover(&r, "w", 2, 0, 0, &frame(2, 0)),
        Err(Refusal::Fenced { .. })
    ));
}

#[test]
fn a_recover_to_a_forgotten_epoch_is_fenced_before_any_seal() {
    let (_d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 2, 0, 0).unwrap();
    assert_eq!(r.forget("w", 2, &[2]), Ok(1));
    assert!(matches!(
        recover(&r, "w", 1, 0, 0, &frame(1, 0)),
        Err(Refusal::Fenced { .. })
    ));
}

#[test]
fn a_forget_never_lifts_a_seal_only_writer_past_the_writer_bound() {
    let (_d, r) = fresh();
    for n in 0..crate::MAX_WRITERS {
        put(&r, &format!("w{n}"), 1, 0, 0).unwrap();
    }
    r.seal("sealed", 3).unwrap();
    assert_eq!(r.forget("sealed", 3, &[]), Ok(0));
    assert_eq!(put(&r, "sealed", 4, 0, 0), Err(Refusal::Full));
}
