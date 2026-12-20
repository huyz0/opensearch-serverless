//! docs/specs/ebs-recopy-time AC-4 on the holder: a drain's or a repair's
//! copy is paced as the bulk class, capped at the recovery rate, while a
//! writer's takes the holder rate.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::copy::lucene_file;
use oss_blob::{BlobStore, Emulator, SliceSource};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{budget, marks_off, settings};
use crate::copy_confirm::CopyFiles;
use crate::local_copy::LocalCopies;

const KIB: usize = 1 << 10;

fn put(s3: &Emulator, key: &str, bytes: usize) -> CopyFile {
    let file = lucene_file(&vec![7_u8; bytes]);
    s3.put(key, &mut SliceSource::new(&file), &mut [0u8; 4096])
        .unwrap();
    CopyFile {
        key: key.to_owned(),
        offset: 0,
        len: file.len() as u64,
    }
}

#[test]
fn a_bulk_copy_is_held_to_the_recovery_rate_and_a_writers_copy_is_not() {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let dir = TempDir::new("holder-classes");
    let copies = LocalCopies::start(
        &settings(&dir, 16 << 20, 100),
        Arc::clone(&s3) as Arc<dyn BlobStore>,
        &budget(),
    )
    .unwrap();
    marks_off(&copies);
    // Holder rate 64 MiB/s, recovery rate 128 KiB/s: the bulk copy is held
    // for 4 s, far past what a writer's copy of the same size takes on a
    // loaded runner (424 ms seen on CI), so the two are told apart.
    copies.set_rates(128 * KIB as u64, 64 << 20);
    let key = |generation| CommitKey {
        term: 1,
        generation,
    };
    let publish = [put(&s3, "t=1/a.seg", 512 * KIB)];
    let bulk = [put(&s3, "t=1/b.seg", 512 * KIB)];
    let started = Instant::now();
    copies
        .copy(("i/0", None), key(1), Files::Whole, &publish)
        .unwrap();
    let writers = started.elapsed();
    let started = Instant::now();
    copies
        .copy_bulk(("i/1", None), key(1), Files::Whole, &bulk)
        .unwrap();
    let drains = started.elapsed();
    assert!(writers < Duration::from_secs(2), "{writers:?}");
    assert!(drains >= Duration::from_millis(3200), "{drains:?}");
}
