//! docs/specs/ebs-accept AC-8 (EA-vi design P): this build keeps its
//! copies under versioned directories an older build never lists, moves an
//! older build's directories under them once, and records each held
//! shard's mode in its pin log.

// A test compares whole small files byte for byte.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};

use oss_blob::FsStore;
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::super::{Shared, pin_log, rebuild};
use super::{LocalCopies, s3, start};
use crate::copy_confirm::CopyFiles;

fn key(generation: u64) -> CommitKey {
    CommitKey {
        term: 1,
        generation,
    }
}

fn files() -> [CopyFile; 2] {
    [
        CopyFile {
            key: "seg/a".to_owned(),
            offset: 0,
            len: 10_000,
        },
        CopyFile {
            key: "pack/p".to_owned(),
            offset: 1_000,
            len: 2_000,
        },
    ]
}

fn keeps(copies: &LocalCopies, shard: &str, k: CommitKey) -> bool {
    copies
        .shared
        .pins
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keeps(shard, k)
}

/// Every file under `dir` and its bytes.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(at) = todo.pop() {
        for entry in std::fs::read_dir(&at).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                todo.push(path);
            } else {
                let bytes = std::fs::read(&path).unwrap();
                out.insert(path, bytes);
            }
        }
    }
    out
}

/// A shard kept the way an `ebs` shard is: from a source other than the
/// object store.
fn keep_on_disks(copies: &LocalCopies, shard: &str) {
    let source = s3();
    copies
        .copy_from(
            (shard, Some("logs")),
            key(5),
            Files::Whole,
            &files(),
            &*source,
        )
        .unwrap();
}

#[test]
fn an_older_builds_start_over_the_versioned_layout_changes_no_file() {
    let bucket = s3();
    let dir = TempDir::new("layout-older-start");
    {
        let copies = start(&dir, &bucket, 1 << 20, 100);
        keep_on_disks(&copies, "e/0");
        copies
            .copy(("h/0", Some("hot")), key(5), Files::Whole, &files()[..1])
            .unwrap();
        assert_eq!(copies.stats().held_on_disks, 1);
    }
    let before = snapshot(dir.path());
    assert!(!before.is_empty());
    // An older build lists only its own directory names: its replay and
    // its rebuild, run over them, find nothing of this build's.
    let old_pins = pin_log::PinFiles::new(dir.path().join(pin_log::OLD_SUBDIR)).unwrap();
    let replayed = old_pins.replay().unwrap();
    assert!(replayed.shards.is_empty());
    assert_eq!(replayed.discarded, 0);
    let old_extents = FsStore::new(dir.path().join(super::super::OLD_SUBDIR)).unwrap();
    let shared = Shared::default();
    rebuild::rebuild(
        &old_extents,
        &Arc::new(oss_blob::copy::Extents::new(100)),
        &shared,
        &|_, _, _| false,
    )
    .unwrap();
    assert_eq!(snapshot(dir.path()), before, "no file changed");
    // This build starts again over both: the older build's empty
    // directories go, and both sets are held with their modes.
    let copies = start(&dir, &bucket, 1 << 20, 100);
    assert!(!dir.path().join(pin_log::OLD_SUBDIR).exists());
    assert!(!dir.path().join(super::super::OLD_SUBDIR).exists());
    assert!(keeps(&copies, "e/0", key(5)));
    assert!(keeps(&copies, "h/0", key(5)));
    assert_eq!(copies.stats().held_on_disks, 1);
}

#[test]
fn an_older_builds_directories_move_under_the_versioned_names_once() {
    let bucket = s3();
    let dir = TempDir::new("layout-move");
    {
        let copies = start(&dir, &bucket, 1 << 20, 100);
        copies
            .copy(("h/0", Some("hot")), key(5), Files::Whole, &files())
            .unwrap();
    }
    // The layout an older build left: the same sets under its names.
    for (old, new) in super::super::layout::MOVES {
        std::fs::rename(dir.path().join(new), dir.path().join(old)).unwrap();
    }
    let copies = start(&dir, &bucket, 1 << 20, 100);
    for (old, new) in super::super::layout::MOVES {
        assert!(!dir.path().join(old).exists(), "{old} moved");
        assert!(dir.path().join(new).is_dir(), "{new} there");
    }
    assert!(keeps(&copies, "h/0", key(5)));
    assert_eq!(copies.stats().rebuilt, 2, "both extents held again");
    assert_eq!(copies.stats().held_on_disks, 0);
}

#[test]
fn an_older_extents_directory_no_older_log_names_gives_way_to_the_versioned_one() {
    let bucket = s3();
    let dir = TempDir::new("layout-both");
    {
        let copies = start(&dir, &bucket, 1 << 20, 100);
        keep_on_disks(&copies, "e/0");
    }
    let kept = snapshot(&dir.path().join(pin_log::SUBDIR));
    // An older build ran after this one and left extents no log names.
    let old_extents = dir.path().join(super::super::OLD_SUBDIR);
    std::fs::create_dir_all(&old_extents).unwrap();
    std::fs::write(old_extents.join("y"), b"older").unwrap();
    std::fs::create_dir_all(dir.path().join(pin_log::OLD_SUBDIR)).unwrap();
    let copies = start(&dir, &bucket, 1 << 20, 100);
    assert!(!old_extents.exists());
    assert!(!dir.path().join(pin_log::OLD_SUBDIR).exists());
    assert_eq!(snapshot(&dir.path().join(pin_log::SUBDIR)), kept);
    assert!(keeps(&copies, "e/0", key(5)));
    assert_eq!(copies.stats().held_on_disks, 1);
}

#[test]
fn an_older_builds_pin_logs_beside_this_builds_stop_the_start_and_nothing_is_removed() {
    let bucket = s3();
    let dir = TempDir::new("layout-both-logs");
    {
        let copies = start(&dir, &bucket, 1 << 20, 100);
        keep_on_disks(&copies, "e/0");
    }
    // An older build that held sets too ran after this one.
    let old_pins = dir.path().join(pin_log::OLD_SUBDIR);
    std::fs::create_dir_all(&old_pins).unwrap();
    std::fs::write(old_pins.join("x.pins"), b"older").unwrap();
    let old_extents = dir.path().join(super::super::OLD_SUBDIR);
    std::fs::create_dir_all(&old_extents).unwrap();
    std::fs::write(old_extents.join("y"), b"older").unwrap();
    let before = snapshot(dir.path());
    let refused = LocalCopies::start(
        &super::settings(&dir, 1 << 20, 100),
        Arc::clone(&bucket) as Arc<dyn oss_blob::BlobStore>,
        &super::budget(),
    );
    assert!(refused.is_err());
    assert_eq!(snapshot(dir.path()), before, "nothing moved or removed");
}

#[test]
fn a_start_cut_between_the_two_moves_is_finished_by_the_next() {
    let bucket = s3();
    let dir = TempDir::new("layout-cut");
    {
        let copies = start(&dir, &bucket, 1 << 20, 100);
        keep_on_disks(&copies, "e/0");
    }
    // The extents moved, the logs not yet: an older build here finds logs
    // and no extents, never extents without their logs.
    std::fs::rename(
        dir.path().join(pin_log::SUBDIR),
        dir.path().join(pin_log::OLD_SUBDIR),
    )
    .unwrap();
    assert_eq!(super::super::layout::MOVES[0].1, super::super::SUBDIR);
    let copies = start(&dir, &bucket, 1 << 20, 100);
    assert!(!dir.path().join(pin_log::OLD_SUBDIR).exists());
    assert!(keeps(&copies, "e/0", key(5)));
    assert_eq!(copies.stats().rebuilt, 2);
    assert_eq!(copies.stats().held_on_disks, 1);
}

#[test]
fn a_log_of_a_later_format_stops_the_start_with_every_log_as_it_was() {
    let bucket = s3();
    let dir = TempDir::new("layout-later");
    {
        let copies = start(&dir, &bucket, 1 << 20, 100);
        keep_on_disks(&copies, "e/0");
        copies
            .copy(("h/0", Some("hot")), key(5), Files::Whole, &files()[..1])
            .unwrap();
    }
    let logs = dir.path().join(pin_log::SUBDIR);
    // A torn tail on one log, which a replay would cut.
    let any = std::fs::read_dir(&logs)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::OpenOptions::new()
        .append(true)
        .open(&any)
        .and_then(|mut f| std::io::Write::write_all(&mut f, &[40, 0, 0, 0, 1, 2]))
        .unwrap();
    pin_log::plant_later(&logs.join(format!("{}.pins", "a".repeat(64))));
    let before = snapshot(dir.path());
    let refused = LocalCopies::start(
        &super::settings(&dir, 1 << 20, 100),
        Arc::clone(&bucket) as Arc<dyn oss_blob::BlobStore>,
        &super::budget(),
    );
    assert!(refused.is_err());
    assert_eq!(snapshot(dir.path()), before, "no log cut or removed");
}

#[test]
fn a_shard_first_kept_from_the_bucket_keeps_its_on_disks_mode_once_kept_so() {
    let bucket = s3();
    let dir = TempDir::new("layout-mode");
    {
        let copies = start(&dir, &bucket, 1 << 20, 100);
        copies
            .copy(("e/0", Some("logs")), key(4), Files::Whole, &files()[..1])
            .unwrap();
        assert_eq!(copies.stats().held_on_disks, 0);
        keep_on_disks(&copies, "e/0");
        assert_eq!(copies.stats().held_on_disks, 1);
    }
    // The log started as a hybrid shard's names the mode now.
    {
        let copies = start(&dir, &bucket, 1 << 20, 100);
        assert_eq!(copies.stats().held_on_disks, 1, "rewritten with the mode");
        // A later copy from the bucket does not clear it.
        copies
            .copy(("e/0", Some("logs")), key(6), Files::Whole, &files()[..1])
            .unwrap();
        assert_eq!(copies.stats().held_on_disks, 1);
    }
    let copies = start(&dir, &bucket, 1 << 20, 100);
    assert_eq!(copies.stats().held_on_disks, 1, "the log keeps the mode");
    assert!(keeps(&copies, "e/0", key(6)));
}

// docs/specs/ebs-health AC-8
#[test]
fn the_indices_kept_on_node_disks_are_counted_once_each_and_named() {
    let bucket = s3();
    let dir = TempDir::new("layout-on-disks-indices");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    assert_eq!(copies.on_disks_indices(), None, "none kept");
    copies
        .copy(("h/0", Some("hot")), key(5), Files::Whole, &files()[..1])
        .unwrap();
    assert_eq!(copies.on_disks_indices(), None, "a hybrid set is not");
    for shard in ["f/0", "e/0", "e/1"] {
        keep_on_disks(&copies, shard);
    }
    assert_eq!(
        copies.on_disks_indices(),
        Some(oss_format::EbsNamed {
            count: 2,
            uuids: vec!["e".to_owned(), "f".to_owned()],
        })
    );
    // More indices than a lease names: counted, none named.
    for i in 0..oss_format::MAX_EBS_UUIDS {
        keep_on_disks(&copies, &format!("g{i}/0"));
    }
    let many = copies.on_disks_indices().expect("kept");
    assert_eq!((many.count, many.uuids.len()), (10, 0));
}
