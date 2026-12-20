//! docs/specs/ebs-extent-checksums AC-6 and AC-7: copies as a node makes
//! them check each file against its own footer; a reader's run of
//! back-to-back files file by file.

use std::sync::Arc;

use oss_blob::copy::{local_key, lucene_file};
use oss_blob::{BlobStore, Emulator, FsStore, S3Op, SliceSource};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::copy_confirm::CopyFile;

use super::{WAIT, extents_dir, start_checked};
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::local_copy::{NoPeer, Peer, PeerSource};

/// Two Lucene files back to back in `pack/q`, and their lengths.
fn pack(corrupt: bool) -> (Vec<u8>, [u64; 2]) {
    let a = lucene_file(b"segment info of a small segment");
    let mut b = lucene_file(&[3_u8; 5_000]);
    if corrupt {
        b[2_000] ^= 0x40;
    }
    let lens = [a.len() as u64, b.len() as u64];
    ([a, b].concat(), lens)
}

fn store_with(bytes: &[u8], seed: u64) -> Arc<Emulator> {
    let store = Arc::new(Emulator::new(64 << 20, seed));
    store
        .put("pack/q", &mut SliceSource::new(bytes), &mut [0u8; 4096])
        .unwrap();
    // Another shard's file, the same on every store.
    store
        .put("pack/r", &mut SliceSource::new(&other()), &mut [0u8; 4096])
        .unwrap();
    store
}

fn other() -> Vec<u8> {
    lucene_file(b"another shard's file")
}

fn on_disk(dir: &TempDir, offset: u64, len: u64) -> bool {
    FsStore::new(extents_dir(dir))
        .unwrap()
        .head(&local_key("pack/q", offset, len))
        .unwrap()
        .is_some()
}

/// Always names one peer.
struct One(Arc<Emulator>);

impl PeerSource for One {
    fn peers(&self, _shard: &str) -> Result<Vec<Peer>, NoPeer> {
        Ok(vec![Peer {
            id: "p1".to_owned(),
            store: Arc::clone(&self.0) as Arc<dyn BlobStore>,
        }])
    }
}

// docs/specs/ebs-extent-checksums AC-7
#[test]
fn a_readers_run_of_files_copies_checked_and_a_corrupt_one_is_counted_apart() {
    for corrupt in [false, true] {
        let (bytes, [a, b]) = pack(corrupt);
        let s3 = store_with(&bytes, 7);
        let dir = TempDir::new("checksums-reader");
        let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, 1 << 20, 100);
        let files = [("pack/q", 0, a), ("pack/q", a, b)];
        assert_eq!(copies.opened("i/0", &mut files.into_iter()), 1, "one run");
        assert!(copies.wait_idle(WAIT));
        let stats = copies.stats();
        assert_eq!(s3.meter().count(S3Op::GetRange), 1, "one GET for the run");
        if corrupt {
            assert_eq!((stats.copied, stats.corrupt, stats.failed), (0, 1, 0));
            assert!(!on_disk(&dir, 0, a + b), "no file left");
            assert_eq!(
                copies.opened("i/0", &mut files.into_iter()),
                0,
                "backed off"
            );
        } else {
            assert_eq!((stats.copied, stats.corrupt, stats.bytes), (1, 0, a + b));
            assert!(on_disk(&dir, 0, a + b));
        }
    }
}

// docs/specs/ebs-extent-checksums AC-7
#[test]
fn a_holders_corrupt_copy_fails_and_is_counted() {
    for corrupt in [false, true] {
        let (bytes, [a, b]) = pack(corrupt);
        let s3 = store_with(&bytes, 7);
        let dir = TempDir::new("checksums-holder");
        let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, 1 << 20, 100);
        let files = [
            CopyFile {
                key: "pack/q".to_owned(),
                offset: 0,
                len: a,
            },
            CopyFile {
                key: "pack/q".to_owned(),
                offset: a,
                len: b,
            },
        ];
        let held = copies.copy(
            ("i/0", None),
            CommitKey {
                term: 1,
                generation: 5,
            },
            Files::Whole,
            &files,
        );
        // The two touching files are one run: one GET, one local file
        // (docs/specs/ebs-holder-copies).
        assert_eq!(s3.meter().count(S3Op::GetRange), 1);
        if corrupt {
            assert_eq!(held, Err(CopyFailure::Failed));
            assert_eq!(copies.stats().corrupt, 1);
            assert!(!on_disk(&dir, 0, a + b), "nothing left");
        } else {
            assert_eq!(held, Ok(()));
            assert!(on_disk(&dir, 0, a + b));
        }
    }
}

// docs/specs/ebs-extent-checksums AC-6
#[test]
fn a_peer_serving_corrupt_bytes_is_blamed_and_s3_copies_in_the_same_batch() {
    let (good, [a, b]) = pack(false);
    let (bad, _) = pack(true);
    let s3 = store_with(&good, 7);
    let peer = store_with(&bad, 9);
    let dir = TempDir::new("checksums-peer");
    let copies = start_checked(&dir, Arc::clone(&s3) as Arc<dyn BlobStore>, 1 << 20, 100);
    assert!(copies.set_peer_source(Arc::new(One(Arc::clone(&peer)))));
    let files = [("pack/q", 0, a), ("pack/q", a, b)];
    assert_eq!(copies.opened("i/0", &mut files.into_iter()), 1);
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!((stats.copied, stats.corrupt, stats.failed), (1, 0, 0));
    assert!(on_disk(&dir, 0, a + b));
    assert_eq!(peer.meter().count(S3Op::GetRange), 1, "asked once");
    assert_eq!(s3.meter().count(S3Op::GetRange), 1, "then S3");
    let peers = copies.peer_stats().expect("peer reads on");
    assert_eq!((peers.asked, peers.corrupt, peers.extents), (1, 1, 0));
    // Left alone as a failing peer: another shard's copy does not ask it.
    let len = other().len() as u64;
    assert_eq!(
        copies.opened("j/0", &mut [("pack/r", 0, len)].into_iter()),
        1
    );
    assert!(copies.wait_idle(WAIT));
    assert_eq!(peer.meter().count(S3Op::GetRange), 1, "not asked again");
    assert_eq!(s3.meter().count(S3Op::GetRange), 2);
    assert_eq!(copies.stats().copied, 2);
}
