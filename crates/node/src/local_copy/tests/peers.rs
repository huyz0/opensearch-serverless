//! Copies from a peer first (docs/specs/ebs-peer-reads AC-2, AC-3, AC-5,
//! AC-7): a peer that holds the extents saves every S3 GET; one that
//! misses costs one call a shard, and S3 copies the rest.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_testkit::TempDir;

use super::{WAIT, body, open, read, s3, start};
use crate::local_copy::{NoPeer, Peer, PeerSource, PeerStats};

/// Always names the same peers.
struct Named(Vec<(&'static str, Arc<Emulator>)>);

impl PeerSource for Named {
    fn peers(&self, _shard: &str) -> Result<Vec<Peer>, NoPeer> {
        if self.0.is_empty() {
            return Err(NoPeer::Unknown);
        }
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

fn empty() -> Arc<Emulator> {
    Arc::new(Emulator::new(64 << 20, 9))
}

/// Copies shard `i/0` with `peers` asked first; the S3 emulator and the
/// peer stats after.
fn copy_with(name: &str, peers: Vec<(&'static str, Arc<Emulator>)>) -> (Arc<Emulator>, PeerStats) {
    let s3 = s3();
    let dir = TempDir::new(name);
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(copies.set_peer_source(Arc::new(Named(peers))));
    assert_eq!(open(&copies), 2);
    assert!(copies.wait_idle(WAIT));
    let stats = copies.stats();
    assert_eq!((stats.copied, stats.bytes, stats.failed), (2, 12_000, 0));
    // What was copied is the blob's bytes, wherever they came from.
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    let before = s3.meter().total();
    assert_eq!(read(&*store, "seg/a", 0, 10_000), body(10_000, 1));
    assert_eq!(
        read(&*store, "pack/p", 1_000, 2_000),
        body(30_000, 2)[1_000..3_000]
    );
    assert_eq!(s3.meter().total(), before, "read from disk");
    (s3, copies.peer_stats().expect("peer reads on"))
}

// docs/specs/ebs-peer-reads AC-2
#[test]
fn a_peer_that_holds_the_extents_saves_every_s3_get() {
    let peer = s3();
    let (s3, stats) = copy_with("peer-holds", vec![("p1", Arc::clone(&peer))]);
    assert_eq!(s3.meter().count(S3Op::GetRange), 0, "no S3 GET");
    assert_eq!(s3.meter().count(S3Op::Get), 0);
    assert_eq!(
        peer.meter().count(S3Op::GetRange),
        2,
        "one peer GET an extent"
    );
    assert_eq!(
        (stats.asked, stats.extents, stats.bytes, stats.not_found),
        (2, 2, 12_000, 0)
    );
}

// docs/specs/ebs-peer-reads AC-3
#[test]
fn a_peer_without_the_shard_is_asked_once_and_s3_copies_each_extent_once() {
    let peer = empty();
    let (s3, stats) = copy_with("peer-misses", vec![("p1", Arc::clone(&peer))]);
    assert_eq!(s3.meter().count(S3Op::GetRange), 2, "one GET an extent");
    assert_eq!(
        peer.meter().count(S3Op::GetRange),
        1,
        "asked once for the shard"
    );
    assert_eq!((stats.asked, stats.not_found, stats.extents), (1, 1, 0));
}

// docs/specs/ebs-peer-reads AC-3
#[test]
fn a_busy_or_failing_peer_is_left_alone_and_s3_copies() {
    let busy = s3();
    busy.throttle_next(S3Op::GetRange, 100);
    let (s3_busy, stats) = copy_with("peer-busy", vec![("p1", busy)]);
    assert_eq!(s3_busy.meter().count(S3Op::GetRange), 2);
    assert_eq!((stats.asked, stats.busy, stats.failed), (1, 1, 0));

    let failing = s3();
    failing.fail_next(S3Op::GetRange, 100);
    let (s3_failing, stats) = copy_with("peer-fails", vec![("p1", failing)]);
    assert_eq!(s3_failing.meter().count(S3Op::GetRange), 2);
    assert_eq!((stats.asked, stats.busy, stats.failed), (1, 0, 1));
}

#[test]
fn the_next_peer_is_asked_when_the_first_misses() {
    let (missing, holding) = (empty(), s3());
    let (s3, stats) = copy_with(
        "peer-second",
        vec![("p1", Arc::clone(&missing)), ("p2", Arc::clone(&holding))],
    );
    assert_eq!(s3.meter().count(S3Op::GetRange), 0);
    assert_eq!(missing.meter().count(S3Op::GetRange), 1);
    assert_eq!(holding.meter().count(S3Op::GetRange), 2);
    assert_eq!((stats.asked, stats.extents, stats.not_found), (3, 2, 1));
}

#[test]
fn at_most_two_peers_are_asked_for_one_extent() {
    let peers = vec![("p1", empty()), ("p2", empty()), ("p3", s3())];
    let third = Arc::clone(&peers[2].1);
    let (s3, stats) = copy_with("peer-two", peers);
    // The first extent asks p1 and p2, both miss, and S3 copies it; the
    // second skips the two that missed and asks p3.
    assert_eq!(s3.meter().count(S3Op::GetRange), 1);
    assert_eq!(third.meter().count(S3Op::GetRange), 1);
    assert_eq!((stats.asked, stats.not_found, stats.extents), (3, 2, 1));
}

// docs/specs/ebs-peer-reads AC-6
#[test]
fn no_peer_named_is_counted_and_s3_copies_as_before() {
    let (s3, stats) = copy_with("peer-none", Vec::new());
    assert_eq!(s3.meter().count(S3Op::GetRange), 2);
    assert_eq!((stats.asked, stats.no_candidate), (0, 1));
}

/// Peer reads off.
struct Off;

impl PeerSource for Off {
    fn peers(&self, _shard: &str) -> Result<Vec<Peer>, NoPeer> {
        Err(NoPeer::Off)
    }
}

// docs/specs/ebs-peer-reads AC-6
#[test]
fn with_peer_reads_off_no_peer_stats_are_shown() {
    let s3 = s3();
    let dir = TempDir::new("peer-off");
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(copies.set_peer_source(Arc::new(Off)));
    assert_eq!(open(&copies), 2);
    assert!(copies.wait_idle(WAIT));
    assert_eq!(copies.peer_stats(), None);
    assert_eq!(s3.meter().count(S3Op::GetRange), 2);
}
