//! The copier of a shard on node disks (docs/specs/ebs-accept EA-iv,
//! AC-7): its extents come from peers only, each peer asked (past the two
//! a shard in the object store asks), and an extent no peer serves fails
//! and backs off, never copied from the object store.

// ARITH: test counts are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op, SliceSource};
use oss_testkit::TempDir;

use super::{WAIT, body, start};
use crate::local_copy::{LocalCopies, NoPeer, OpenedOnDisks, Peer, PeerSource};

/// A blob of shard 3 of index `logs` (uuid `u1`).
const SEG: &str = "segments/logs#u1#3/t=1/b1";

/// The blob's two files: one extent.
const FILES: [(&str, u64, u64); 2] = [(SEG, 0, 4_000), (SEG, 4_000, 6_000)];

/// Always names the same peers.
struct Named(Vec<(&'static str, Arc<Emulator>)>);

impl PeerSource for Named {
    fn peers(&self, _shard: &str) -> Result<Vec<Peer>, NoPeer> {
        Ok(self
            .0
            .iter()
            .map(|(id, store)| Peer {
                id: (*id).to_owned(),
                store: Arc::clone(store) as Arc<dyn BlobStore>,
            })
            .collect())
    }
}

/// A store holding the blob, or none.
fn store(holds: bool) -> Arc<Emulator> {
    let store = Arc::new(Emulator::new(64 << 20, 9));
    if holds {
        store
            .put(
                SEG,
                &mut SliceSource::new(&body(10_000, 1)),
                &mut [0u8; 4096],
            )
            .unwrap();
    }
    store
}

/// The object store's reads.
fn gets(s3: &Emulator) -> u64 {
    s3.meter().count(S3Op::GetRange) + s3.meter().count(S3Op::Get)
}

/// Opens shard `logs/3` with `peers` named, on node disks under `uuid`
/// when given; the object store (holding the blob too) and the copies
/// once idle.
fn copied(
    name: &str,
    peers: Vec<(&'static str, Arc<Emulator>)>,
    uuid: Option<&str>,
) -> (Arc<Emulator>, Arc<LocalCopies>, TempDir) {
    let s3 = store(true);
    let dir = TempDir::new(name);
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(copies.set_peer_source(Arc::new(Named(peers))));
    if let Some(uuid) = uuid {
        copies.opened_on_disks(
            "logs/3",
            Some(OpenedOnDisks {
                uuid: uuid.into(),
                writer: None,
                holders: Box::default(),
            }),
        );
    }
    assert_eq!(copies.opened("logs/3", &mut FILES.iter().copied()), 1);
    assert!(copies.wait_idle(WAIT));
    (s3, copies, dir)
}

// docs/specs/ebs-accept AC-7
#[test]
fn every_peer_is_asked_and_the_object_store_never_is() {
    let peers = vec![
        ("p1", store(false)),
        ("p2", store(false)),
        ("p3", store(true)),
    ];
    let third = Arc::clone(&peers[2].1);
    let (s3, copies, _dir) = copied("on-disks-copy", peers, Some("u1"));
    assert_eq!((copies.stats().copied, copies.stats().failed), (1, 0));
    assert_eq!(third.meter().count(S3Op::GetRange), 1, "the third peer");
    assert_eq!(gets(&s3), 0, "never the object store");
}

// docs/specs/ebs-accept AC-7
#[test]
fn an_extent_no_peer_serves_fails_and_is_never_copied_from_the_object_store() {
    let peer = store(false);
    let (s3, copies, _dir) = copied(
        "on-disks-unserved",
        vec![("p1", Arc::clone(&peer))],
        Some("u1"),
    );
    assert_eq!(gets(&peer), 1, "asked once, not again as missed");
    let stats = copies.stats();
    assert_eq!((stats.copied, stats.failed), (0, 1));
    assert_eq!(gets(&s3), 0);
    let reads = copies.on_disks_read_stats().expect("counted");
    assert_eq!(reads.unserved_copies, 1);
    // The same shard in the object store, or recreated there under another
    // uuid, is copied from it once its peer misses.
    for uuid in [None, Some("u2")] {
        let (s3, copies, _dir) = copied("on-disks-hybrid", vec![("p1", store(false))], uuid);
        assert_eq!(copies.stats().copied, 1, "{uuid:?}");
        assert_eq!(s3.meter().count(S3Op::GetRange), 1);
    }
}

/// Another blob of the same shard.
const SEG2: &str = "segments/logs#u1#3/t=1/b2";

// docs/specs/ebs-accept AC-7
#[test]
fn a_peer_that_missed_lately_is_asked_last_never_skipped() {
    // p1 holds both blobs but fails its first call; p2 holds only the first.
    let p1 = store(true);
    p1.put(
        SEG2,
        &mut SliceSource::new(&body(8_000, 3)),
        &mut [0u8; 4096],
    )
    .unwrap();
    p1.fail_next(S3Op::GetRange, 1);
    let p2 = store(true);
    let s3 = store(true);
    let dir = TempDir::new("on-disks-cooled-copy");
    let copies = start(&dir, &s3, 1 << 20, 100);
    let named = vec![("p1", Arc::clone(&p1)), ("p2", Arc::clone(&p2))];
    assert!(copies.set_peer_source(Arc::new(Named(named))));
    copies.opened_on_disks(
        "logs/3",
        Some(OpenedOnDisks {
            uuid: "u1".into(),
            writer: None,
            holders: Box::default(),
        }),
    );
    let files = [FILES[0], FILES[1], (SEG2, 0, 8_000)];
    assert_eq!(copies.opened("logs/3", &mut files.iter().copied()), 2);
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!((stats.copied, stats.failed), (2, 0));
    // The first blob: p1 fails, p2 copies it. The second: p2 first (it
    // does not hold it), then p1, cooling, copies it.
    assert_eq!((gets(&p1), gets(&p2)), (2, 2));
    assert_eq!(gets(&s3), 0);
}
