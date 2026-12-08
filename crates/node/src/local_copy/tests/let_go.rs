//! docs/specs/ebs-disk-weights AC-10: a writer's release drops every set
//! below its generation, the newest kept one too, keeps the rest, deletes
//! what nothing names, and survives a restart through the pin log.

use std::sync::PoisonError;

use oss_blob::copy::local_key;
use oss_blob::{BlobStore, FsStore};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{LocalCopies, extents_dir, s3, start};
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::disk_class::{Mark, Marks};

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

fn keeps(copies: &LocalCopies, k: CommitKey) -> bool {
    copies
        .shared
        .pins
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .keeps("i/0", k)
}

fn on_disk(dir: &TempDir, key: &str, offset: u64, len: u64) -> bool {
    FsStore::new(extents_dir(dir))
        .unwrap()
        .head(&local_key(key, offset, len))
        .unwrap()
        .is_some()
}

/// Sets over 5 (seg/a) and 6 (pack/p) for shard `i/0`.
fn two_sets(copies: &LocalCopies) {
    let seg = [file("seg/a", 0, 10_000)];
    let pack = [file("pack/p", 0, 2_000)];
    copies
        .copy(("i/0", Some("logs")), key(5), Files::Whole, &seg)
        .unwrap();
    copies
        .copy(("i/0", Some("logs")), key(6), Files::Whole, &pack)
        .unwrap();
}

// docs/specs/ebs-disk-weights AC-10
#[test]
fn a_release_drops_the_newest_set_below_and_survives_a_restart() {
    let dir = TempDir::new("let-go-restart");
    let s3 = s3();
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        two_sets(&copies);
        // A request over 7 would keep 6; a release at 6 keeps it too.
        copies.release("i/0", 6).unwrap();
        assert!(!keeps(&copies, key(5)) && keeps(&copies, key(6)));
        assert!(!on_disk(&dir, "seg/a", 0, 10_000), "seg/a let go");
        assert!(on_disk(&dir, "pack/p", 0, 2_000));
        // Below what is kept: no change.
        copies.release("i/0", 3).unwrap();
        copies.release("other/0", 9).unwrap();
        assert!(keeps(&copies, key(6)));
    }
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        assert!(!keeps(&copies, key(5)) && keeps(&copies, key(6)));
        // A set taken after the release is logged after it.
        copies
            .copy(
                ("i/0", Some("logs")),
                key(7),
                Files::Over(key(6)),
                &[file("seg/a", 0, 10_000)],
            )
            .unwrap();
    }
    {
        let copies = start(&dir, &s3, 1 << 20, 100);
        assert!(keeps(&copies, key(6)) && keeps(&copies, key(7)));
        // At 8 the newest sets below go as well: the shard is not held.
        copies.release("i/0", 8).unwrap();
        assert!(!keeps(&copies, key(6)) && !keeps(&copies, key(7)));
        assert!(copies.held_shards().is_empty());
        assert!(!on_disk(&dir, "pack/p", 0, 2_000));
        // An increment over the dropped set needs the whole list.
        assert_eq!(
            copies.copy(("i/0", None), key(9), Files::Over(key(7)), &[]),
            Err(CopyFailure::NeedWhole)
        );
    }
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(!keeps(&copies, key(7)));
    assert!(copies.held_shards().is_empty());
}

// docs/specs/ebs-disk-weights AC-10
#[test]
fn a_release_is_applied_past_flood_stage() {
    let dir = TempDir::new("let-go-flood");
    let s3 = s3();
    let copies = start(&dir, &s3, 1 << 20, 100);
    two_sets(&copies);
    let all = Mark::Free(u64::MAX);
    copies.set_marks(Marks {
        low: all,
        high: all,
        flood: all,
        enabled: true,
    });
    copies.release("i/0", 7).unwrap();
    assert!(copies.held_shards().is_empty());
    assert_eq!(copies.disk_use().pinned, 0.0);
}
