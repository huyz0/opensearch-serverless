//! AC-5, AC-7: the incarnation, a torn tail, corruption and a second
//! opener.

use super::*;
use crate::decide::ReadRange;
use crate::error::OpenError;
use crate::journal::segment_name;
use crate::replay::INCARNATION;

fn reopen(disk: &MemDisk) -> Result<QuorumReplica, OpenError> {
    QuorumReplica::open_segments(Box::new(disk.clone()), 1 << 20)
}

fn newest_segment(disk: &MemDisk) -> String {
    use crate::disk::Disk;
    let mut names: Vec<_> = disk
        .names()
        .unwrap()
        .into_iter()
        .filter(|n| n.ends_with(".seg"))
        .collect();
    names.sort();
    names.pop().unwrap()
}

#[test]
fn the_incarnation_is_made_once_and_a_new_directory_gets_another() {
    let (d, r) = fresh();
    let id = r.incarnation();
    drop(r);
    assert_eq!(reopen(&d).unwrap().incarnation(), id);
    d.crash();
    assert_eq!(reopen(&d).unwrap().incarnation(), id);
    assert_ne!(fresh().1.incarnation(), id);
}

#[test]
fn segments_without_the_id_or_the_id_without_segments_refuse() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    drop(r);
    let seg = newest_segment(&d);
    let lost_id = d.clone();
    lost_id.lose(INCARNATION);
    assert!(matches!(reopen(&lost_id), Err(OpenError::Incarnation)));

    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    drop(r);
    let names: Vec<String> = {
        use crate::disk::Disk;
        d.names()
            .unwrap()
            .into_iter()
            .filter(|n| n.ends_with(".seg"))
            .collect()
    };
    for n in names {
        d.lose(&n);
    }
    assert!(matches!(reopen(&d), Err(OpenError::Incarnation)));
    assert!(seg.ends_with(".seg"));
}

#[test]
fn a_header_naming_another_incarnation_refuses() {
    let (d, r) = fresh();
    drop(r);
    d.with_file(INCARNATION, |bytes| bytes[0] ^= 1);
    assert!(matches!(reopen(&d), Err(OpenError::Incarnation)));
}

#[test]
fn a_start_that_never_finished_starts_again() {
    let d = MemDisk::default();
    // The first segment is written and synced, then the crash comes before
    // the incarnation file is.
    d.fail_from(5);
    assert!(QuorumReplica::open_segments(Box::new(d.clone()), 1 << 20).is_err());
    d.crash();
    let r = reopen(&d).unwrap();
    put(&r, "w", 1, 0, 0).unwrap();
}

#[test]
fn a_torn_tail_is_cut_and_the_entries_before_it_are_kept() {
    let (d, r) = fresh();
    // Entry 0 is large enough that compaction never moves its segment.
    let big = vec![7u8; 300 << 10];
    put_with(&r, "w", 1, 0, 0, None, 0, &big).unwrap();
    put(&r, "w", 1, 0, 1).unwrap();
    drop(r);
    let seg = newest_segment(&d);
    d.with_file(&seg, |bytes| {
        let cut = bytes.len().saturating_sub(3);
        bytes.truncate(cut);
    });
    let r = reopen(&d).unwrap();
    assert_eq!(put(&r, "w", 1, 0, 2), Err(Refusal::Gap { last: Some(0) }));
    put(&r, "w", 1, 0, 1).unwrap();
    drop(r);
    // The cut is on disk: the next open finds no bad frame in what is now
    // an older segment.
    let r = reopen(&d).unwrap();
    assert_eq!(r.seal("w", 1).unwrap().last, Some(1));
    assert_eq!(
        read(&r, "w", 1, 0, 1).unwrap().0,
        vec![(0, big), (1, frame(1, 1))]
    );
}

#[test]
fn a_bad_frame_before_good_ones_refuses() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 1, 0, 1).unwrap();
    drop(r);
    // The newest segment is the one this open rolled to; damage the one
    // holding the entries, now older.
    let mut segs: Vec<String> = {
        use crate::disk::Disk;
        d.names()
            .unwrap()
            .into_iter()
            .filter(|n| n.ends_with(".seg"))
            .collect()
    };
    segs.sort();
    let holding = segs
        .iter()
        .rev()
        .nth(1)
        .cloned()
        .unwrap_or_else(|| segment_name(1));
    let frame0 = frame(1, 0);
    d.with_file(&holding, |bytes| {
        let at = bytes
            .windows(frame0.len())
            .position(|w| w == frame0.as_slice())
            .unwrap();
        bytes[at] ^= 0xff;
    });
    assert!(matches!(reopen(&d), Err(OpenError::Corrupt(_))));
}

#[test]
fn a_corrupt_entry_read_back_is_corrupt() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    r.seal("w", 1).unwrap();
    let frame0 = frame(1, 0);
    let seg = newest_segment(&d);
    d.with_file(&seg, |bytes| {
        let at = bytes
            .windows(frame0.len())
            .position(|w| w == frame0.as_slice())
            .unwrap();
        bytes[at] ^= 0xff;
    });
    assert_eq!(read(&r, "w", 1, 0, 0), Err(Refusal::Corrupt));
    // A headers read reads the entry whole and checks it too.
    let headers = ReadRange {
        writer: "w",
        epoch: 1,
        from: 0,
        to: 0,
        max_bytes: usize::MAX,
        headers: true,
    };
    assert_eq!(r.read(&headers, &mut Vec::new()), Err(Refusal::Corrupt));
}

#[test]
fn a_second_opener_is_refused_until_the_first_closes() {
    let (d, r) = fresh();
    assert!(matches!(reopen(&d), Err(OpenError::Locked)));
    drop(r);
    reopen(&d).unwrap();
}

#[test]
fn the_fs_disk_opens_locks_and_replays() {
    let dir = oss_testkit::TempDir::new("quorum-log");
    let open = || QuorumReplica::open(Box::new(crate::disk::FsDisk::new(dir.path()).unwrap()));
    let r = open().unwrap();
    let id = r.incarnation();
    put(&r, "w", 1, 0, 0).unwrap();
    put(&r, "w", 1, 0, 1).unwrap();
    assert!(matches!(open(), Err(OpenError::Locked)));
    drop(r);
    let r = open().unwrap();
    assert_eq!(r.incarnation(), id);
    r.seal("w", 1).unwrap();
    assert_eq!(
        read(&r, "w", 1, 0, 1).unwrap().0,
        vec![(0, frame(1, 0)), (1, frame(1, 1))]
    );
}

#[test]
fn an_id_file_whose_bytes_never_landed_is_an_unfinished_start() {
    let (d, r) = fresh();
    let id = r.incarnation();
    drop(r);
    d.with_file(INCARNATION, Vec::clear);
    let r = reopen(&d).unwrap();
    assert_ne!(r.incarnation(), id);
    put(&r, "w", 1, 0, 0).unwrap();
    drop(r);
    // Not when the journal holds something.
    d.with_file(INCARNATION, Vec::clear);
    assert!(matches!(reopen(&d), Err(OpenError::Incarnation)));
}

#[test]
fn a_torn_entry_whose_bytes_hold_a_record_is_still_a_torn_tail() {
    let (d, r) = fresh();
    put(&r, "w", 1, 0, 0).unwrap();
    // A frame whose bytes are themselves a well-formed journal record.
    let mut inner = Vec::new();
    crate::codec::encode(
        &mut inner,
        &crate::codec::Record::Epoch {
            writer: "x",
            meta: crate::state::WriterMeta::default(),
        },
    );
    let mut evil = vec![0u8; 64];
    evil.extend_from_slice(&inner);
    evil.extend_from_slice(&[0u8; 64]);
    put_with(&r, "w", 1, 0, 1, Some(0), 0, &evil).unwrap();
    drop(r);
    let seg = newest_segment(&d);
    d.with_file(&seg, |bytes| {
        let cut = bytes.len().saturating_sub(10);
        bytes.truncate(cut);
    });
    let r = reopen(&d).unwrap();
    assert_eq!(r.seal("w", 1).unwrap().last, Some(0));
}
