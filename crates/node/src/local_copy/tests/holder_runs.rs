//! docs/specs/ebs-holder-copies AC-1 to AC-3: a holder reads touching
//! files of one blob with one GET, kept as one run, each file checked.

use std::sync::Arc;

use oss_blob::copy::{local_key, lucene_file};
use oss_blob::{BlobStore, Emulator, FsStore, S3Op, SliceSource};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{extents_dir, read, start_checked};
use crate::copy_confirm::CopyFiles;

/// A blob of a 10-byte header then these files back to back; each file's
/// `(offset, len)`.
fn blob(s3: &Emulator, key: &str, bodies: &[&[u8]]) -> Vec<(u64, u64)> {
    let mut bytes = vec![0xEE_u8; 10];
    let mut at = Vec::new();
    for body in bodies {
        let file = lucene_file(body);
        at.push((bytes.len() as u64, file.len() as u64));
        bytes.extend_from_slice(&file);
    }
    s3.put(key, &mut SliceSource::new(&bytes), &mut [0u8; 4096])
        .unwrap();
    at
}

fn files(key: &str, at: &[(u64, u64)]) -> Vec<CopyFile> {
    at.iter()
        .map(|(offset, len)| CopyFile {
            key: key.to_owned(),
            offset: *offset,
            len: *len,
        })
        .collect()
}

fn key(generation: u64) -> CommitKey {
    CommitKey {
        term: 1,
        generation,
    }
}

fn on_disk(dir: &TempDir, key: &str, offset: u64, len: u64) -> bool {
    FsStore::new(extents_dir(dir))
        .unwrap()
        .head(&local_key(key, offset, len))
        .unwrap()
        .is_some()
}

// docs/specs/ebs-holder-copies AC-1, AC-3
#[test]
fn a_commit_of_two_segments_and_a_deletions_blob_takes_one_get_a_blob() {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let one = blob(&s3, "t=1/_0.seg", &[b"si", &[1_u8; 3_000], b"cfe"]);
    let two = blob(&s3, "t=1/_1.seg", &[b"si", &[2_u8; 500]]);
    let liv = blob(&s3, "t=1/_0-1.seg", &[b"live docs"]);
    let dir = TempDir::new("holder-runs");
    let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, 1 << 20, 100);
    let mut all = files("t=1/_0.seg", &one);
    all.extend(files("t=1/_1.seg", &two));
    all.extend(files("t=1/_0-1.seg", &liv));
    let start = s3.meter().total();
    copies
        .copy(("i/0", None), key(5), Files::Whole, &all)
        .unwrap();
    assert_eq!(s3.meter().count(S3Op::GetRange), 3, "one GET a blob");
    assert_eq!(s3.meter().total() - start, 3, "no other request");
    assert_eq!(copies.stats().copied, 3);
    let run = |at: &[(u64, u64)]| (at[0].0, at.iter().map(|f| f.1).sum::<u64>());
    let (offset, len) = run(&one);
    assert!(on_disk(&dir, "t=1/_0.seg", offset, len), "one file a run");
    // Each file is served from the run, for this node's reads and a
    // peer's (the extents index is the peer handler's allowlist).
    for (offset, len) in &one {
        assert_eq!(
            copies.extents().covering("t=1/_0.seg", *offset, *len),
            Some((one[0].0, len_of(&one)))
        );
    }
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    let before = s3.meter().total();
    let (o, l) = one[1];
    assert_eq!(
        read(&*store, "t=1/_0.seg", o, l),
        lucene_file(&[1_u8; 3_000])
    );
    assert_eq!(s3.meter().total(), before, "read from disk");
    // The same commit again: everything on disk, nothing read.
    copies
        .copy(("i/0", None), key(5), Files::Whole, &all)
        .unwrap();
    assert_eq!(s3.meter().total(), before, "nothing read again");
}

fn len_of(at: &[(u64, u64)]) -> u64 {
    at.iter().map(|f| f.1).sum()
}

// docs/specs/ebs-holder-copies AC-2
#[test]
fn a_file_already_held_splits_the_runs_around_it_and_is_not_read_again() {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let at = blob(&s3, "t=1/_0.seg", &[b"first", b"middle", b"last"]);
    let dir = TempDir::new("holder-runs-split");
    let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, 1 << 20, 100);
    let all = files("t=1/_0.seg", &at);
    copies
        .copy(("i/0", None), key(5), Files::Whole, &all[1..2])
        .unwrap();
    assert_eq!(s3.meter().count(S3Op::GetRange), 1);
    copies
        .copy(
            ("i/0", None),
            key(6),
            Files::Over(key(5)),
            &[all[0].clone(), all[2].clone()],
        )
        .unwrap();
    assert_eq!(
        s3.meter().count(S3Op::GetRange),
        3,
        "the files on each side, the middle not again"
    );
    for (offset, len) in &at {
        assert!(on_disk(&dir, "t=1/_0.seg", *offset, *len));
    }
}

// docs/specs/ebs-holder-copies AC-1 (a run outlives the release of some
// of its files' pins while others still pin it)
#[test]
fn a_run_stays_while_any_of_its_files_is_pinned() {
    let s3 = Arc::new(Emulator::new(64 << 20, 7));
    let at = blob(&s3, "t=1/_0.seg", &[b"first", b"middle", b"last"]);
    let dir = TempDir::new("holder-runs-release");
    let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, 1 << 20, 100);
    let all = files("t=1/_0.seg", &at);
    copies
        .copy(("i/0", None), key(5), Files::Whole, &all)
        .unwrap();
    let two = &all[..2];
    copies
        .copy(("i/0", None), key(6), Files::Over(key(5)), two)
        .unwrap();
    // Over 6: the set of 5, the only one naming the last file, is released.
    copies
        .copy(("i/0", None), key(7), Files::Over(key(6)), two)
        .unwrap();
    assert!(on_disk(&dir, "t=1/_0.seg", at[0].0, len_of(&at)));
    let before = s3.meter().total();
    copies
        .copy(("i/0", None), key(8), Files::Over(key(7)), two)
        .unwrap();
    assert_eq!(s3.meter().total(), before, "the run still serves both");
}
