//! docs/specs/ebs-accept AC-6: a holder copies an `ebs` commit from the
//! nodes the asker named, with no request to the object store and nothing
//! counted as the holder's bucket fetches; a run no source holds refuses.

// ARITH: test request counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use oss_blob::copy::local_key;
use oss_blob::{BlobError, BlobResult, BlobStore, FsStore};
use oss_cluster::pins::{CommitKey, Files};
use oss_testkit::TempDir;
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse};
use oss_transport::actions::copy_confirm::CopyFile;

use super::{body, extents_dir, read, s3, start};
use crate::copy_confirm::{CopyFailure, CopyFiles};
use crate::local_copy::Dial;
use crate::peer_blob::BlobPeer;

/// A source node holding whole blobs.
struct Source {
    blobs: Vec<(&'static str, Vec<u8>)>,
    calls: AtomicU64,
}

impl BlobPeer for Source {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let Some((_, bytes)) = self.blobs.iter().find(|(k, _)| *k == ask.key) else {
            return answer(BlobReadResponse::NotFound);
        };
        let len = bytes.len() as u64;
        if ask.start >= len {
            return Err(BlobError::NotFound);
        }
        let end = (ask.start + u64::from(ask.len)).min(len);
        answer(BlobReadResponse::Found {
            object_len: len,
            bytes: &bytes[ask.start as usize..end as usize],
        })
    }
}

fn holding_both() -> Arc<Source> {
    Arc::new(Source {
        blobs: vec![("seg/a", body(10_000, 1)), ("pack/p", body(30_000, 2))],
        calls: AtomicU64::new(0),
    })
}

fn dial(sources: Vec<(&'static str, Arc<Source>)>) -> Dial {
    Box::new(move |id: &str| {
        sources
            .iter()
            .find(|(name, _)| *name == id)
            .map(|(_, s)| (Arc::clone(s) as Arc<dyn BlobPeer>, false))
    })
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

const KEY: CommitKey = CommitKey {
    term: 1,
    generation: 5,
};

fn names(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|n| (*n).to_owned()).collect()
}

#[test]
fn a_holder_copies_from_the_named_sources_with_no_bucket_request() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let writer = holding_both();
    assert!(copies.set_hold_dial(dial(vec![("w", Arc::clone(&writer))])));
    let before = bucket.meter().total();
    copies
        .copy_peers(
            ("i/0", None),
            (KEY, Files::Whole),
            &files(),
            (&names(&["w"]), false, None),
        )
        .unwrap();
    assert_eq!(bucket.meter().total(), before, "no object-store request");
    assert_eq!(writer.calls.load(Ordering::Relaxed), 2, "one read a run");
    let local = FsStore::new(extents_dir(&dir)).unwrap();
    for f in &files() {
        let on_disk = local.head(&local_key(&f.key, f.offset, f.len)).unwrap();
        assert!(on_disk.is_some(), "{} on disk", f.key);
    }
    let fetched = copies.holder_copies();
    assert_eq!((fetched.gets, fetched.bytes), (0, 0), "no bucket fetch");
    let hold = copies.peer_hold();
    assert_eq!(hold.calls.load(Ordering::Relaxed), 2);
    assert_eq!(hold.bytes.load(Ordering::Relaxed), 12_000);
    let store = copies.reader_store(Arc::clone(&bucket) as Arc<dyn BlobStore>);
    assert_eq!(
        read(&*store, "pack/p", 1_500, 100),
        body(30_000, 2)[1_500..1_600]
    );
    assert_eq!(bucket.meter().total(), before, "read from disk");
}

#[test]
fn no_dial_or_no_source_holding_a_run_refuses_with_no_bucket_request() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy-none");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let before = bucket.meter().total();
    let ask = |copies: &crate::local_copy::LocalCopies, generation| {
        copies.copy_peers(
            ("i/0", None),
            (
                CommitKey {
                    term: 1,
                    generation,
                },
                Files::Whole,
            ),
            &files(),
            (&names(&["w", "gone"]), false, None),
        )
    };
    assert_eq!(ask(&copies, 5), Err(CopyFailure::NoSource), "no dial");
    // The writer holds only the segment: the pack run finds no source.
    let partial = Arc::new(Source {
        blobs: vec![("seg/a", body(10_000, 1))],
        calls: AtomicU64::new(0),
    });
    copies.set_hold_dial(dial(vec![("w", partial)]));
    assert_eq!(ask(&copies, 6), Err(CopyFailure::NoSource));
    assert_eq!(bucket.meter().total(), before, "never the bucket");
    assert_eq!(copies.peer_hold().exhausted.load(Ordering::Relaxed), 1);
    let local = FsStore::new(extents_dir(&dir)).unwrap();
    assert!(
        local
            .head(&local_key("pack/p", 1_000, 2_000))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_copy_whose_asker_stopped_waiting_is_expired_with_no_read() {
    let bucket = s3();
    let dir = TempDir::new("peer-copy-late");
    let copies = start(&dir, &bucket, 1 << 20, 100);
    let writer = holding_both();
    copies.set_hold_dial(dial(vec![("w", Arc::clone(&writer))]));
    let late = Some(std::time::Instant::now());
    assert_eq!(
        copies.copy_peers(
            ("i/0", None),
            (KEY, Files::Whole),
            &files(),
            (&names(&["w"]), false, late),
        ),
        Err(CopyFailure::Expired)
    );
    assert_eq!(writer.calls.load(Ordering::Relaxed), 0);
}
