//! The real disk and a replica's log on it (docs/specs/ebs-state-role AC-22).

// ARITH: test indices and counts are small and bounded.
#![allow(clippy::arithmetic_side_effects)]
use oss_state::disk::Disk;
use oss_state::fsdisk::FsDisk;
use oss_state::snapshot::{self, Meta};
use oss_state::wal::Wal;
use oss_state::{Entry, Kv, Op, Persist};

fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("oss-state-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

fn entry(i: u64) -> Entry {
    Entry {
        term: 1,
        index: i,
        op: Op::Create {
            key: format!("k{i}"),
            value: vec![1; 50],
            rand: i,
        },
    }
}

#[test]
fn files_append_read_truncate_and_names_are_plain() {
    let d = dir("files");
    let disk = FsDisk::open(d.join("nested")).unwrap();
    let f = disk.open("a", true).unwrap();
    assert!(f.is_empty().unwrap());
    f.append(b"hello").unwrap();
    f.append(b" world").unwrap();
    f.sync().unwrap();
    disk.sync_dir().unwrap();
    let mut buf = [0u8; 5];
    f.read_at(6, &mut buf).unwrap();
    assert_eq!(&buf, b"world");
    assert!(f.read_at(8, &mut buf).is_err());
    f.truncate(5).unwrap();
    assert_eq!(f.len().unwrap(), 5);
    assert!(disk.open("a", true).is_err(), "create fails if it exists");
    assert!(disk.open("missing", false).is_err());
    for bad in ["", "../x", "a/b", ".hidden"] {
        assert!(disk.open(bad, true).is_err(), "{bad}");
    }
    assert_eq!(disk.names().unwrap(), vec!["a".to_string()]);
    disk.remove("a").unwrap();
    assert!(disk.names().unwrap().is_empty());
    // An existing directory opens as it is, once the first disk is gone.
    drop(f);
    drop(disk);
    FsDisk::open(d.join("nested")).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_log_and_a_snapshot_survive_a_reopen_and_compaction() {
    let d = dir("log");
    let disk = FsDisk::open(&d).unwrap();
    let (mut wal, _) = Wal::open_with(disk.clone(), 400).unwrap();
    for i in 1..=20 {
        let p = Persist {
            seq: i,
            hard: None,
            truncate_from: None,
            append: vec![entry(i)],
            rebase: None,
            snapshot: None,
        };
        wal.write(&p).unwrap();
    }
    wal.sync().unwrap();
    let mut kv = Kv::new(1 << 20);
    kv.apply(&Op::Create {
        key: "k1".into(),
        value: b"v".to_vec(),
        rand: 1,
    });
    snapshot::write(
        disk.as_ref(),
        Meta {
            index: 15,
            term: 1,
            digest: 4,
            members: oss_state::members::Members::bootstrap(&[1]),
        },
        &kv,
        true,
    )
    .unwrap();
    wal.compact_to(15).unwrap();
    drop(wal);
    drop(disk);
    let disk = FsDisk::open(&d).unwrap();
    let (_, rec) = Wal::open_with(disk.clone(), 400).unwrap();
    assert!(rec.base > 0 && rec.base <= 15, "{}", rec.base);
    assert_eq!(rec.log.last().map(|e| e.index), Some(20));
    let s = snapshot::load_newest(disk.as_ref(), 1 << 20)
        .unwrap()
        .unwrap();
    assert_eq!(s.meta.index, 15);
    assert_eq!(s.kv.fingerprint(), kv.fingerprint());
    let _ = std::fs::remove_dir_all(&d);
}

#[test]
fn a_second_replica_cannot_open_a_directory_in_use() {
    let d = dir("lock");
    let first = FsDisk::open(&d).unwrap();
    assert!(FsDisk::open(&d).is_err());
    assert!(
        first.names().unwrap().is_empty(),
        "the lock is not a file of the log"
    );
    drop(first);
    FsDisk::open(&d).unwrap();
    let _ = std::fs::remove_dir_all(&d);
}
