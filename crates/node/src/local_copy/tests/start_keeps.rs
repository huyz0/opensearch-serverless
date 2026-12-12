//! docs/specs/ebs-accept AC-8 (EA-vi design, start never deletes): a
//! start never deletes a file a shard on node disks pins, nor cuts its
//! log at damage that is not a crash's cut append; it stops instead.

// ARITH: test sizes are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]
// A test compares whole small files byte for byte.
#![allow(clippy::disallowed_methods)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, PoisonError};

use oss_blob::BlobStore;
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::super::pin_log;
use super::{LocalCopies, budget, s3, settings, start};
use crate::copy_confirm::CopyFiles;

fn key(generation: u64) -> CommitKey {
    CommitKey {
        term: 1,
        generation,
    }
}

fn file(key: &str, offset: u64, len: u64) -> CopyFile {
    CopyFile {
        key: key.to_owned(),
        offset,
        len,
    }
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

fn keeps(copies: &LocalCopies, shard: &str, k: CommitKey) -> bool {
    copies
        .shared
        .pins
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keeps(shard, k)
}

fn try_start(dir: &TempDir, bytes: u64, max: usize) -> Result<Arc<LocalCopies>, String> {
    LocalCopies::start(
        &settings(dir, bytes, max),
        s3() as Arc<dyn BlobStore>,
        &budget(),
    )
}

/// `e/0` kept as a shard on node disks (3 runs in one 6,000-byte file) and
/// `h/0` from the bucket (one 10,000-byte file).
fn two_shards(dir: &TempDir) {
    let bucket = s3();
    let copies = start(dir, &bucket, 1 << 20, 100);
    let source = s3();
    copies
        .copy_from(
            ("e/0", Some("logs")),
            key(5),
            Files::Whole,
            &[
                file("pack/p", 0, 1_000),
                file("pack/p", 1_000, 2_000),
                file("pack/p", 3_000, 3_000),
            ],
            &*source,
        )
        .unwrap();
    copies
        .copy(
            ("h/0", Some("hot")),
            key(5),
            Files::Whole,
            &[file("seg/a", 0, 10_000)],
        )
        .unwrap();
}

#[test]
fn a_lowered_extent_bound_stops_the_start_rather_than_drop_a_shard_on_node_disks() {
    let dir = TempDir::new("start-keeps-count");
    two_shards(&dir);
    let before = snapshot(dir.path());
    // An index of two extents no longer names e/0's three runs.
    assert!(try_start(&dir, 1 << 20, 2).is_err());
    assert_eq!(snapshot(dir.path()), before, "nothing deleted or cut");
    // Back at a bound that holds it, both shards are there.
    let copies = start(&dir, &s3(), 1 << 20, 100);
    assert!(keeps(&copies, "e/0", key(5)));
    assert!(keeps(&copies, "h/0", key(5)));
}

#[test]
fn under_a_lowered_byte_bound_a_shards_on_node_disks_files_are_held_first() {
    let dir = TempDir::new("start-keeps-bytes");
    two_shards(&dir);
    // Room for e/0's 6,000 bytes and not h/0's 10,000 too: whatever the
    // listing order, e/0's are held and h/0's file is the one deleted.
    let copies = start(&dir, &s3(), 9_000, 100);
    assert_eq!(copies.stats().rebuilt, 1);
    assert_eq!(copies.stats().discarded, 1);
    assert!(keeps(&copies, "e/0", key(5)));
    drop(copies);
    let before = snapshot(dir.path());
    // Below e/0's own bytes the start stops, and deletes nothing.
    assert!(try_start(&dir, 5_000, 100).is_err());
    assert_eq!(snapshot(dir.path()), before, "nothing deleted");
}

#[test]
fn a_pinned_file_of_the_wrong_length_on_node_disks_is_left_where_it_is() {
    let dir = TempDir::new("start-keeps-length");
    two_shards(&dir);
    let extents = dir.path().join("extents.v2");
    // Touching runs are copied into one file.
    let bad = extents.join(oss_blob::copy::local_key("pack/p", 0, 6_000));
    assert!(bad.is_file(), "{}", bad.display());
    std::fs::write(&bad, b"short").unwrap();
    let copies = start(&dir, &s3(), 1 << 20, 100);
    assert_eq!(std::fs::read(&bad).unwrap(), b"short", "not deleted");
    assert_eq!(copies.stats().rebuilt, 1, "the other one held");
    assert!(keeps(&copies, "e/0", key(5)));
}

/// The log of `shard` under `dir`.
fn log_of(dir: &TempDir, shard: &str) -> PathBuf {
    let logs = pin_log::PinFiles::new(dir.path().join(pin_log::SUBDIR)).unwrap();
    logs.path(shard)
}

/// Flips a byte inside the second frame's payload of the log at `path`.
fn damage_second_frame(path: &Path) {
    let mut bytes = std::fs::read(path).unwrap();
    let first = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize + 8;
    bytes[first + 8 + 2] ^= 0x40;
    std::fs::write(path, bytes).unwrap();
}

#[test]
fn damage_inside_a_log_on_node_disks_stops_the_start_and_keeps_the_log() {
    let dir = TempDir::new("start-keeps-damage");
    two_shards(&dir);
    {
        // A third frame, so the damaged second one is followed by one.
        let copies = start(&dir, &s3(), 1 << 20, 100);
        copies
            .copy_from(
                ("e/0", Some("logs")),
                key(6),
                Files::Over(key(5)),
                &[file("seg/a", 0, 10_000)],
                &*s3(),
            )
            .unwrap();
    }
    let log = log_of(&dir, "e/0");
    damage_second_frame(&log);
    let before = snapshot(dir.path());
    assert!(try_start(&dir, 1 << 20, 100).is_err());
    assert_eq!(snapshot(dir.path()), before, "the log kept whole");
}

#[test]
fn damage_to_the_first_frame_of_a_log_with_frames_after_it_stops_the_start() {
    let dir = TempDir::new("start-keeps-first");
    two_shards(&dir);
    let log = log_of(&dir, "e/0");
    let mut bytes = std::fs::read(&log).unwrap();
    bytes[8 + 1] ^= 0x40;
    std::fs::write(&log, bytes).unwrap();
    let before = snapshot(dir.path());
    assert!(try_start(&dir, 1 << 20, 100).is_err());
    assert_eq!(snapshot(dir.path()), before, "the log kept whole");
}

#[test]
fn damage_inside_a_hybrid_shards_log_cuts_it_as_before() {
    let dir = TempDir::new("start-keeps-hybrid");
    two_shards(&dir);
    {
        let copies = start(&dir, &s3(), 1 << 20, 100);
        copies
            .copy(
                ("h/0", Some("hot")),
                key(6),
                Files::Over(key(5)),
                &[file("pack/p", 0, 1_000)],
            )
            .unwrap();
    }
    let log = log_of(&dir, "h/0");
    damage_second_frame(&log);
    let copies = start(&dir, &s3(), 1 << 20, 100);
    assert_eq!(copies.stats().torn_pins, 1);
    assert!(keeps(&copies, "e/0", key(5)));
    // Cut at the damaged frame: the shard frame alone is left, so h/0 is
    // no longer held.
    assert!(!keeps(&copies, "h/0", key(5)));
    assert!(!keeps(&copies, "h/0", key(6)));
}

#[test]
fn a_flipped_frame_length_inside_a_log_on_node_disks_stops_the_start() {
    let dir = TempDir::new("start-keeps-length-flip");
    two_shards(&dir);
    let log = log_of(&dir, "e/0");
    let mut bytes = std::fs::read(&log).unwrap();
    let first = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize + 8;
    // The second frame's length, one short: it no longer checks, and its
    // end is within the file.
    bytes[first] = bytes[first].wrapping_sub(1);
    std::fs::write(&log, bytes).unwrap();
    let before = snapshot(dir.path());
    assert!(try_start(&dir, 1 << 20, 100).is_err());
    assert_eq!(snapshot(dir.path()), before, "the log kept whole");
}

#[test]
fn zeros_a_crash_left_after_a_log_on_node_disks_are_cut() {
    let dir = TempDir::new("start-keeps-zeros");
    two_shards(&dir);
    let log = log_of(&dir, "e/0");
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .and_then(|mut f| std::io::Write::write_all(&mut f, &[0; 4096]))
        .unwrap();
    let copies = start(&dir, &s3(), 1 << 20, 100);
    assert_eq!(copies.stats().torn_pins, 1);
    assert!(keeps(&copies, "e/0", key(5)));
}

#[test]
fn a_crashs_cut_append_to_a_log_on_node_disks_is_cut_as_before() {
    let dir = TempDir::new("start-keeps-torn");
    two_shards(&dir);
    let log = log_of(&dir, "e/0");
    // A whole head and part of a 40-byte payload: it runs past the end.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&log)
        .and_then(|mut f| std::io::Write::write_all(&mut f, &[40, 0, 0, 0, 9, 9, 9, 9, 1, 2, 3]))
        .unwrap();
    let copies = start(&dir, &s3(), 1 << 20, 100);
    assert_eq!(copies.stats().torn_pins, 1);
    assert!(keeps(&copies, "e/0", key(5)));
}
