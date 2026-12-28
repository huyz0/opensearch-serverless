//! The write-ahead log on the simulated disk (docs/specs/ebs-state-role AC-12 to AC-15).

use oss_state::disk::Disk;
use oss_state::sim::SimDisk;
use oss_state::wal::{Record, Wal, WalError, decode, encode};
use oss_state::{Entry, HardState, Op, Persist};

fn entry(index: u64, term: u64) -> Entry {
    Entry {
        term,
        index,
        op: Op::Create {
            key: format!("k{index}"),
            value: vec![index as u8; 40],
            rand: index,
        },
    }
}

fn persist(seq: u64, hard: Option<HardState>, trunc: Option<u64>, append: Vec<Entry>) -> Persist {
    Persist {
        seq,
        hard,
        truncate_from: trunc,
        append,
        rebase: None,
        snapshot: None,
    }
}

#[test]
fn what_was_synced_comes_back_with_truncations_applied() {
    let disk = SimDisk::new(1);
    let (mut wal, rec) = Wal::open_with(disk.clone(), 300).unwrap();
    assert!(rec.log.is_empty());
    let hard = HardState {
        term: 3,
        vote: Some(2),
    };
    wal.write(&persist(
        1,
        Some(hard),
        None,
        (1..=6).map(|i| entry(i, 1)).collect(),
    ))
    .unwrap();
    wal.write(&persist(2, None, Some(5), vec![entry(5, 3), entry(6, 3)]))
        .unwrap();
    wal.sync().unwrap();
    assert!(disk.sizes().len() > 1, "the log rolled: {:?}", disk.sizes());
    disk.crash(1000);
    let (_, rec) = Wal::open_with(disk, 300).unwrap();
    assert_eq!(rec.hard, hard);
    assert_eq!(rec.log.len(), 6);
    assert_eq!(rec.log[4], entry(5, 3));
    assert_eq!(rec.log[3], entry(4, 1));
}

#[test]
fn unsynced_bytes_may_be_lost_and_a_torn_tail_is_cut_off() {
    for seed in 0..40 {
        let disk = SimDisk::new(seed);
        let (mut wal, _) = Wal::open(disk.clone()).unwrap();
        wal.write(&persist(1, None, None, vec![entry(1, 1), entry(2, 1)]))
            .unwrap();
        wal.sync().unwrap();
        wal.write(&persist(2, None, None, vec![entry(3, 1), entry(4, 1)]))
            .unwrap();
        disk.crash(1000);
        let (mut wal, rec) = Wal::open(disk.clone()).unwrap();
        assert!((2..=4).contains(&rec.log.len()), "seed {seed}");
        assert_eq!(&rec.log[..2], &[entry(1, 1), entry(2, 1)]);
        // The log goes on from the cut.
        let next = u64::try_from(rec.log.len()).unwrap() + 1;
        wal.write(&persist(3, None, None, vec![entry(next, 1)]))
            .unwrap();
        wal.sync().unwrap();
        let (_, again) = Wal::open(disk).unwrap();
        assert_eq!(again.log.len(), rec.log.len() + 1);
    }
}

#[test]
fn a_bad_frame_before_the_logs_end_refuses_to_start() {
    let disk = SimDisk::new(5);
    let (mut wal, _) = Wal::open_with(disk.clone(), 200).unwrap();
    for i in 1..=8 {
        wal.write(&persist(i, None, None, vec![entry(i, 1)]))
            .unwrap();
    }
    wal.sync().unwrap();
    let first = disk.names().unwrap().into_iter().min().unwrap();
    disk.corrupt(&first, 20);
    let r = Wal::open_with(disk, 200);
    assert!(
        matches!(r, Err(WalError::Corrupt(_))),
        "{:?}",
        r.map(|_| ())
    );
}

#[test]
fn a_gap_in_the_entries_is_corrupt_and_a_failed_sync_is_an_error() {
    let disk = SimDisk::new(6);
    let (mut wal, _) = Wal::open(disk.clone()).unwrap();
    wal.write(&persist(1, None, None, vec![entry(1, 1), entry(3, 1)]))
        .unwrap();
    wal.sync().unwrap();
    assert!(matches!(Wal::open(disk), Err(WalError::Corrupt(_))));
    let disk = SimDisk::new(7);
    disk.set_sync_failure(1000);
    let (mut wal, _) = Wal::open(disk).unwrap();
    wal.write(&persist(1, None, None, vec![entry(1, 1)]))
        .unwrap();
    assert!(matches!(wal.sync(), Err(WalError::Io(_))));
}

#[test]
fn writing_nothing_is_nothing_to_sync() {
    let (mut wal, _) = Wal::open(SimDisk::new(12)).unwrap();
    wal.write(&persist(1, None, None, Vec::new())).unwrap();
    wal.sync().unwrap();
}

#[test]
fn frames_round_trip_and_garbage_does_not_decode() {
    let ops = [
        Op::Noop,
        Op::Swap {
            key: "k".into(),
            expected: 9,
            value: b"v".to_vec(),
            rand: 3,
        },
        Op::Delete {
            key: "k".into(),
            expected: 4,
        },
    ];
    for (i, op) in ops.into_iter().enumerate() {
        let r = Record::Entry(Entry {
            term: 2,
            index: i as u64 + 1,
            op,
        });
        let mut buf = Vec::new();
        encode(&r, &mut buf);
        assert_eq!(decode(&buf[8..]), Some(r));
    }
    for r in [
        Record::Truncate(7),
        Record::Hard(HardState {
            term: 1,
            vote: None,
        }),
    ] {
        let mut buf = Vec::new();
        encode(&r, &mut buf);
        assert_eq!(decode(&buf[8..]), Some(r));
        // A trailing byte or a missing one is not a record.
        let mut long = buf[8..].to_vec();
        long.push(0);
        assert_eq!(decode(&long), None);
        assert_eq!(decode(&buf[8..buf.len() - 1]), None);
    }
    assert_eq!(decode(&[99]), None);
    assert_eq!(decode(&[]), None);
    assert_eq!(
        decode(&[2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 77]),
        None
    );
}

#[test]
fn the_simulated_disk_keeps_files_until_it_is_told_otherwise() {
    let disk = SimDisk::new(9);
    let f = disk.open("a", true).unwrap();
    assert!(f.is_empty().unwrap());
    f.append(b"hello").unwrap();
    assert_eq!(f.len().unwrap(), 5);
    let mut two = [0u8; 2];
    f.read_at(3, &mut two).unwrap();
    assert_eq!(&two, b"lo");
    assert!(f.read_at(4, &mut two).is_err());
    f.truncate(2).unwrap();
    assert_eq!(f.len().unwrap(), 2);
    assert!(disk.open("a", true).is_err());
    assert!(disk.open("b", false).is_err());
    disk.sync_dir().unwrap();
    f.sync().unwrap();
    disk.crash(1000);
    assert_eq!(disk.names().unwrap(), vec!["a".to_owned()]);
    disk.remove("a").unwrap();
    assert!(disk.names().unwrap().is_empty());
    // A file never made durable can vanish at a crash.
    let gone = (0..40).any(|s| {
        let d = SimDisk::new(s);
        d.open("x", true).unwrap();
        d.crash(1000);
        d.names().unwrap().is_empty()
    });
    assert!(gone);
}

#[test]
fn after_a_failed_sync_nothing_touches_the_disk_again() {
    let disk = SimDisk::new(8);
    let (mut wal, _) = Wal::open(disk.clone()).unwrap();
    wal.write(&persist(1, None, None, vec![entry(1, 1)]))
        .unwrap();
    disk.set_sync_failure(1000);
    assert!(wal.sync().is_err());
    disk.set_sync_failure(0);
    // A retry on a healthy disk is refused too: it could report success
    // for pages the first sync lost.
    assert!(wal.sync().is_err());
    assert!(
        wal.write(&persist(2, None, None, vec![entry(2, 1)]))
            .is_err()
    );
}

#[test]
fn a_damaged_sector_with_good_frames_after_it_is_not_a_torn_tail() {
    let disk = SimDisk::new(10);
    let (mut wal, _) = Wal::open(disk.clone()).unwrap();
    for i in 1..=5 {
        wal.write(&persist(i, None, None, vec![entry(i, 1)]))
            .unwrap();
    }
    wal.sync().unwrap();
    let only = disk.names().unwrap().remove(0);
    // Inside the second frame's body: its length is intact, the third frame follows.
    disk.corrupt(&only, 90);
    assert!(matches!(Wal::open(disk), Err(WalError::Corrupt(_))));
}

#[test]
fn a_vote_changed_within_a_term_and_a_truncate_of_everything_are_corrupt() {
    for records in [
        vec![
            Record::Hard(HardState {
                term: 2,
                vote: Some(1),
            }),
            Record::Hard(HardState {
                term: 2,
                vote: Some(2),
            }),
        ],
        vec![Record::Entry(entry(1, 1)), Record::Truncate(0)],
    ] {
        let disk = SimDisk::new(11);
        let file = disk.open("wal-00000000000000000001", true).unwrap();
        let mut buf = Vec::new();
        for r in &records {
            encode(r, &mut buf);
        }
        file.append(&buf).unwrap();
        file.sync().unwrap();
        disk.sync_dir().unwrap();
        assert!(matches!(Wal::open(disk), Err(WalError::Corrupt(_))));
    }
}

fn rebase(at: u64) -> Persist {
    Persist {
        rebase: Some(at),
        ..persist(0, None, None, Vec::new())
    }
}

#[test]
fn compacting_deletes_old_segments_and_recovery_starts_after_them() {
    let disk = SimDisk::new(21);
    let (mut wal, _) = Wal::open_with(disk.clone(), 300).unwrap();
    for i in 1..=30 {
        wal.write(&persist(i, None, None, vec![entry(i, 1)]))
            .unwrap();
    }
    wal.sync().unwrap();
    let before = disk.sizes().len();
    assert!(before > 3, "{before}");
    wal.compact_to(20).unwrap();
    let after = disk.sizes().len();
    assert!(after < before, "{after} < {before}");
    // Nothing past the snapshot goes: every entry above 20 is still there.
    drop(wal);
    let (mut wal, rec) = Wal::open_with(disk.clone(), 300).unwrap();
    assert!(rec.base <= 20, "{}", rec.base);
    assert_eq!(rec.log.first().map(|e| e.index), Some(rec.base + 1));
    assert_eq!(rec.log.last().map(|e| e.index), Some(30));
    // The log goes on from where it was.
    wal.write(&persist(31, None, None, vec![entry(31, 1)]))
        .unwrap();
    wal.sync().unwrap();
    let (_, rec) = Wal::open_with(disk, 300).unwrap();
    assert_eq!(rec.log.last().map(|e| e.index), Some(31));
}

#[test]
fn a_rebase_drops_every_entry_and_the_log_continues_after_it() {
    let disk = SimDisk::new(22);
    let (mut wal, _) = Wal::open(disk.clone()).unwrap();
    wal.write(&persist(
        1,
        None,
        None,
        (1..=5).map(|i| entry(i, 1)).collect(),
    ))
    .unwrap();
    wal.write(&rebase(40)).unwrap();
    wal.write(&persist(2, None, None, vec![entry(41, 2)]))
        .unwrap();
    wal.sync().unwrap();
    let (_, rec) = Wal::open(disk).unwrap();
    assert_eq!((rec.base, rec.log.len()), (40, 1));
    assert_eq!(rec.log[0], entry(41, 2));
}

#[test]
fn a_cut_below_a_segment_start_is_taken_but_below_a_snapshot_is_corrupt() {
    // The oldest segment left starts at 5; the cut at 4 replaced entries
    // that lived in a deleted segment.
    let soft = SimDisk::new(23);
    let file = soft.open("wal-00000000000000000002", true).unwrap();
    let mut buf = Vec::new();
    for r in [
        Record::Hard(HardState {
            term: 1,
            vote: None,
        }),
        Record::Start(5),
        Record::Entry(entry(6, 1)),
        Record::Truncate(4),
        Record::Entry(entry(4, 2)),
    ] {
        encode(&r, &mut buf);
    }
    file.append(&buf).unwrap();
    file.sync().unwrap();
    soft.sync_dir().unwrap();
    let (_, rec) = Wal::open(soft).unwrap();
    assert_eq!((rec.base, rec.log.len()), (3, 1));

    let hard = SimDisk::new(24);
    let file = hard.open("wal-00000000000000000001", true).unwrap();
    let mut buf = Vec::new();
    for r in [Record::Rebase(5), Record::Truncate(4)] {
        encode(&r, &mut buf);
    }
    file.append(&buf).unwrap();
    file.sync().unwrap();
    hard.sync_dir().unwrap();
    assert!(matches!(Wal::open(hard), Err(WalError::Corrupt(_))));
}

#[test]
fn a_segment_that_does_not_start_where_the_last_ended_is_corrupt() {
    let disk = SimDisk::new(25);
    for (name, records) in [
        (
            "wal-00000000000000000001",
            vec![Record::Entry(entry(1, 1)), Record::Entry(entry(2, 1))],
        ),
        (
            "wal-00000000000000000002",
            vec![
                Record::Hard(HardState {
                    term: 1,
                    vote: None,
                }),
                Record::Start(7),
            ],
        ),
    ] {
        let file = disk.open(name, true).unwrap();
        let mut buf = Vec::new();
        for r in &records {
            encode(r, &mut buf);
        }
        file.append(&buf).unwrap();
        file.sync().unwrap();
    }
    disk.sync_dir().unwrap();
    assert!(matches!(Wal::open(disk), Err(WalError::Corrupt(_))));
}

#[test]
fn start_and_rebase_records_round_trip() {
    for r in [Record::Start(9), Record::Rebase(12)] {
        let mut buf = Vec::new();
        encode(&r, &mut buf);
        assert_eq!(decode(&buf[8..]), Some(r));
    }
}

#[test]
fn a_newest_segment_that_lost_its_start_gets_a_fresh_one_so_old_ones_can_go() {
    let disk = SimDisk::new(26);
    let (mut wal, _) = Wal::open_with(disk.clone(), 100).unwrap();
    wal.write(&persist(1, None, None, vec![entry(1, 1), entry(2, 1)]))
        .unwrap();
    wal.write(&persist(2, None, None, vec![entry(3, 1)]))
        .unwrap();
    wal.sync().unwrap();
    drop(wal);
    // A crash left the newest segment with nothing in it.
    let newest = disk.names().unwrap().into_iter().max().unwrap();
    disk.open(&newest, false).unwrap().truncate(0).unwrap();
    let (mut wal, rec) = Wal::open_with(disk.clone(), 100).unwrap();
    let kept = rec.log.len() as u64;
    wal.write(&persist(3, None, None, vec![entry(kept + 1, 1)]))
        .unwrap();
    wal.sync().unwrap();
    // Everything before is covered by a snapshot: the old segments go.
    wal.compact_to(kept).unwrap();
    drop(wal);
    let (_, rec) = Wal::open_with(disk, 100).unwrap();
    assert_eq!(rec.base, kept);
    assert_eq!(rec.log.first().map(|e| e.index), Some(kept + 1));
}
