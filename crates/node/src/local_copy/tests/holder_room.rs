//! docs/specs/ebs-disk-weights AC-8: a holder past flood stage refuses
//! before any GET with its pins unchanged, and a copy failing on a full
//! filesystem answers no room.

use std::sync::Arc;

use oss_blob::copy::lucene_file;
use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::start_checked;
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::disk_class::{Mark, Marks};

/// A blob holding one Lucene file of `n` bytes of body; the file's extent.
fn one_file(s3: &Emulator, key: &str, n: usize) -> Vec<CopyFile> {
    let file = lucene_file(&vec![7_u8; n]);
    s3.put(key, &mut SliceSource::new(&file), &mut [0u8; 4096])
        .unwrap();
    vec![CopyFile {
        key: key.to_owned(),
        offset: 0,
        len: file.len() as u64,
    }]
}

fn key(generation: u64) -> CommitKey {
    CommitKey {
        term: 1,
        generation,
    }
}

/// Byte watermarks no disk has free: past flood stage.
fn flooded() -> Marks {
    let all = Mark::Free(u64::MAX);
    Marks {
        low: all,
        high: all,
        flood: all,
        enabled: true,
    }
}

// docs/specs/ebs-disk-weights AC-8
#[test]
fn past_flood_stage_a_holder_refuses_with_no_get_and_its_pins_unchanged() {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let first = one_file(&s3, "t=1/_0.seg", 2_000);
    let next = one_file(&s3, "t=1/_1.seg", 1_000);
    let dir = TempDir::new("holder-flood");
    let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, 1 << 20, 100);
    copies
        .copy(("i/0", None), key(5), Files::Whole, &first)
        .unwrap();
    let before = copies.sets_from("i/0", 0);
    copies.set_marks(flooded());
    let requests = s3.meter().total();
    let refused = copies.stats().refused;
    for (shard, files) in [("i/0", &next), ("j/0", &first)] {
        assert_eq!(
            copies.copy((shard, None), key(6), Files::Whole, files),
            Err(CopyFailure::NoRoom),
            "{shard}"
        );
    }
    assert_eq!(s3.meter().total(), requests, "no request");
    assert_eq!(copies.stats().refused, refused + 2);
    assert_eq!(copies.sets_from("i/0", 0), before, "pins unchanged");
    assert!(copies.sets_from("j/0", 0).is_empty(), "nothing pinned");
    // With the marks off the same copy goes ahead.
    copies.set_marks(Marks {
        enabled: false,
        ..Marks::default()
    });
    copies
        .copy(("i/0", None), key(6), Files::Whole, &next)
        .unwrap();
    assert_eq!(s3.meter().count(S3Op::GetRange), 2);
}

// docs/specs/ebs-disk-weights AC-8
#[test]
fn a_copy_failing_on_a_full_filesystem_answers_no_room() {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let files = one_file(&s3, "t=1/_0.seg", 2_000);
    let dir = TempDir::new("holder-enospc");
    let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, 1 << 20, 100);
    // The watermarks are off (start_checked), so only the failed write
    // tells the disk is full.
    // A failure with room is a failed copy.
    s3.fail_next(S3Op::GetRange, 1);
    assert_eq!(
        copies.copy(("i/0", None), key(5), Files::Whole, &files),
        Err(CopyFailure::Failed)
    );
    // The same failure with fewer bytes free than the file is no room.
    // (Room is made and the copy tried once more, which fails too.)
    *copies.shared.disk.free.lock().unwrap() = Some(10);
    s3.fail_next(S3Op::GetRange, 2);
    assert_eq!(
        copies.copy(("i/0", None), key(6), Files::Whole, &files),
        Err(CopyFailure::NoRoom)
    );
    assert_eq!(s3.meter().count(S3Op::GetRange), 3);
}
