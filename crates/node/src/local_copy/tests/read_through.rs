//! Peer read-through (docs/specs/ebs-holder-routing AC-1 to AC-5, AC-7,
//! AC-8): a search's ranged read of a shard's blob that misses the local
//! copies asks one peer before S3 while read-through is on, and only
//! counts that it would have while it is off.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use oss_blob::emulator::faults::Latency;
use oss_blob::{BlobStore, ByteRange, Emulator, S3Op, SliceSource};
use oss_testkit::TempDir;

use super::{body, read, start};
use crate::local_copy::{
    LocalCopies, MAX_READ_THROUGH, NoPeer, Peer, PeerSource, READ_DEADLINE, ReadPeers, ReadStats,
};

/// A blob of shard 3 of index `logs`.
const SEG: &str = "segments/logs#u1#3/t=1/b1";
/// A blob of shard 4 of the same index.
const OTHER: &str = "segments/logs#u1#4/t=1/b1";
/// A node pack's blob.
const PACK: &str = "packs/n1/e=00000000000000000001/00000000000000000002";
/// The size of each blob.
const LEN: usize = 20_000;

/// Names peer `p1` for every shard, asked while `on`.
struct Source {
    on: AtomicBool,
    found: Result<(), NoPeer>,
    peer: Arc<Emulator>,
}

impl PeerSource for Source {
    fn peers(&self, _shard: &str) -> Result<Vec<Peer>, NoPeer> {
        Err(NoPeer::Off)
    }

    fn read_peers(&self, _shard: &str) -> Result<ReadPeers, NoPeer> {
        self.found?;
        Ok(ReadPeers {
            on: self.on.load(Ordering::Relaxed),
            ids: vec!["p1".to_owned()],
        })
    }

    fn read_store(&self, id: &str) -> Option<Arc<dyn BlobStore>> {
        assert_eq!(id, "p1");
        Some(Arc::clone(&self.peer) as Arc<dyn BlobStore>)
    }
}

fn store_with(keys: &[&str], len: usize) -> Arc<Emulator> {
    let store = Arc::new(Emulator::new(64 << 20, 3));
    for key in keys {
        store
            .put(key, &mut SliceSource::new(&body(len, 5)), &mut [0u8; 4096])
            .unwrap();
    }
    store
}

/// Copies over an S3 holding the blobs, with `source` installed (none
/// when `None`).
struct Rig {
    _dir: TempDir,
    s3: Arc<Emulator>,
    copies: Arc<LocalCopies>,
    store: Arc<dyn BlobStore>,
}

fn rig(name: &str, source: Option<Source>) -> Rig {
    let dir = TempDir::new(name);
    let s3 = store_with(&[SEG, OTHER, PACK], LEN);
    let copies = start(&dir, &s3, 1 << 20, 100);
    if let Some(source) = source {
        assert!(copies.set_peer_source(Arc::new(source)));
    }
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    Rig {
        _dir: dir,
        s3,
        copies,
        store,
    }
}

fn source(on: bool, peer: Arc<Emulator>) -> Source {
    Source {
        on: AtomicBool::new(on),
        found: Ok(()),
        peer,
    }
}

fn gets(store: &Emulator) -> u64 {
    store
        .meter()
        .count(S3Op::GetRange)
        .saturating_add(store.meter().count(S3Op::Get))
}

impl Rig {
    fn stats(&self) -> ReadStats {
        self.copies.read_through_stats().unwrap_or_default()
    }

    /// Reads 1,000 bytes of `key` at 500 and checks them.
    fn read_checked(&self, key: &str) {
        assert_eq!(
            read(&*self.store, key, 500, 1_000),
            body(LEN, 5)[500..1_500],
            "{key}"
        );
    }
}

// docs/specs/ebs-holder-routing AC-1
#[test]
fn while_off_no_peer_is_called_and_the_shadow_counts_the_miss() {
    let peer = store_with(&[SEG], LEN);
    let rig = rig("read-through-off", Some(source(false, Arc::clone(&peer))));
    rig.read_checked(SEG);
    assert_eq!(gets(&peer), 0, "no peer call");
    assert_eq!(gets(&rig.s3), 1);
    let stats = rig.stats();
    assert_eq!((stats.shadow, stats.asked, stats.hits), (1, 0, 0));

    // With no source at all (no peer reads wired), nothing is counted.
    let bare = self::rig("read-through-bare", None);
    bare.read_checked(SEG);
    assert_eq!(bare.copies.read_through_stats(), None);
}

// docs/specs/ebs-holder-routing AC-2
#[test]
fn a_peer_holding_the_range_answers_it_with_no_s3_get() {
    let peer = store_with(&[SEG], LEN);
    let rig = rig("read-through-hit", Some(source(true, Arc::clone(&peer))));
    rig.read_checked(SEG);
    assert_eq!(gets(&rig.s3), 0, "no S3 GET");
    assert_eq!(peer.meter().count(S3Op::GetRange), 1, "one peer call");
    let stats = rig.stats();
    assert_eq!((stats.asked, stats.hits, stats.bytes), (1, 1, 1_000));
    // Nothing the peer sent was kept: a second read asks it again.
    rig.read_checked(SEG);
    assert_eq!(peer.meter().count(S3Op::GetRange), 2);
    assert_eq!(rig.copies.extents().covering(SEG, 500, 1_000), None);
}

// docs/specs/ebs-holder-routing AC-3
#[test]
fn a_peer_without_the_range_costs_one_s3_get_at_once_and_is_not_asked_again_for_the_shard() {
    let peer = store_with(&[], LEN);
    let rig = rig(
        "read-through-not-found",
        Some(source(true, Arc::clone(&peer))),
    );
    let started = Instant::now();
    rig.read_checked(SEG);
    assert!(
        started.elapsed() < READ_DEADLINE,
        "no wait for the deadline"
    );
    assert_eq!((gets(&peer), gets(&rig.s3)), (1, 1));
    rig.read_checked(SEG);
    assert_eq!(gets(&peer), 1, "the shard cools down");
    assert_eq!(gets(&rig.s3), 2);
    // Another shard of the same peer is still asked.
    rig.read_checked(OTHER);
    assert_eq!(gets(&peer), 2);
    let stats = rig.stats();
    assert_eq!((stats.not_found, stats.cooling, stats.asked), (2, 1, 2));
}

// docs/specs/ebs-holder-routing AC-4
#[test]
fn a_peer_past_the_deadline_is_noted_slow_and_skipped_for_every_shard() {
    let peer = store_with(&[SEG, OTHER], LEN);
    // The peer's own deadline answers unavailable once it has passed.
    peer.set_latency(
        S3Op::GetRange,
        Latency::fixed(READ_DEADLINE + Duration::from_millis(5)),
    );
    peer.fail_next(S3Op::GetRange, 1);
    let rig = rig("read-through-slow", Some(source(true, Arc::clone(&peer))));
    rig.read_checked(SEG);
    assert_eq!((gets(&peer), gets(&rig.s3)), (1, 1));
    rig.read_checked(OTHER);
    assert_eq!(gets(&peer), 1, "a slow peer cools for every shard");
    assert_eq!(gets(&rig.s3), 2);
    let stats = rig.stats();
    assert_eq!((stats.timed_out, stats.cooling, stats.failed), (1, 1, 0));
}

// docs/specs/ebs-holder-routing AC-3
#[test]
fn a_busy_peer_sends_the_read_to_s3_at_once() {
    let peer = store_with(&[SEG], LEN);
    peer.throttle_next(S3Op::GetRange, 1);
    let rig = rig("read-through-busy", Some(source(true, Arc::clone(&peer))));
    rig.read_checked(SEG);
    assert_eq!(gets(&rig.s3), 1);
    let stats = rig.stats();
    assert_eq!((stats.busy, stats.timed_out), (1, 0));
}

#[test]
fn a_peer_failing_after_its_first_byte_fails_the_read_with_no_s3_get() {
    let peer = store_with(&[SEG], LEN);
    peer.lose_response_next(S3Op::GetRange, 1);
    let rig = rig("read-through-cut", Some(source(true, Arc::clone(&peer))));
    let mut got = 0u64;
    let read = rig.store.get(
        SEG,
        ByteRange::From {
            start: 0,
            len: 1_000,
        },
        &mut [0u8; 4096],
        &mut |c: &[u8]| {
            got += c.len() as u64;
            Ok(())
        },
    );
    // The emulator streams the range, then loses the answer.
    assert_eq!(got, 1_000);
    assert!(read.is_err(), "bytes seen cannot be taken back");
    assert_eq!(gets(&rig.s3), 0);
    assert_eq!(rig.stats().failed, 1);
}

// docs/specs/ebs-holder-routing AC-5
#[test]
fn no_peer_is_asked_for_a_whole_get_a_long_range_a_pack_or_another_key() {
    let peer = store_with(&[SEG, PACK], LEN);
    let rig = rig("read-through-skips", Some(source(true, Arc::clone(&peer))));
    let big = "segments/logs#u1#3/t=1/big";
    let long = usize::try_from(MAX_READ_THROUGH).unwrap() + 1;
    for store in [&rig.s3, &peer] {
        store
            .put(big, &mut SliceSource::new(&body(long, 1)), &mut [0u8; 4096])
            .unwrap();
    }
    let mut sink = |_: &[u8]| Ok(());
    rig.store
        .get(SEG, ByteRange::Full, &mut [0u8; 4096], &mut sink)
        .unwrap();
    // Longer than one peer call: past 1 MiB.
    let len = MAX_READ_THROUGH + 1;
    let mut wide = vec![0u8; 2 << 20];
    rig.store
        .get(big, ByteRange::From { start: 0, len }, &mut wide, &mut sink)
        .unwrap();
    rig.read_checked(PACK);
    let mut s3: u64 = 3;
    for key in [
        "seg/a",
        "segments/logs#u1#x/t=1/b",
        "segments/logs#u1#3/manifest",
    ] {
        // Keys naming no shard's term blob (missing in S3 is fine here).
        let _ = rig.store.get(
            key,
            ByteRange::From { start: 0, len: 10 },
            &mut [0u8; 64],
            &mut sink,
        );
        s3 = s3.saturating_add(1);
    }
    assert_eq!(gets(&peer), 0, "no peer call");
    assert_eq!(gets(&rig.s3), s3);
    let stats = rig.stats();
    assert_eq!((stats.packs, stats.asked, stats.shadow), (1, 0, 0));
    assert_eq!(stats.long, 2, "the whole GET and the range past 1 MiB");
}

// docs/specs/ebs-holder-routing AC-5, AC-8
#[test]
fn reads_with_no_candidate_go_to_s3_counted_by_reason() {
    for (found, reason) in [
        (NoPeer::NoZone, 0),
        (NoPeer::OtherZone, 1),
        (NoPeer::Unknown, 2),
        (NoPeer::Off, 3),
    ] {
        let peer = store_with(&[SEG], LEN);
        let mut src = source(true, Arc::clone(&peer));
        src.found = Err(found);
        let rig = rig("read-through-none", Some(src));
        rig.read_checked(SEG);
        assert_eq!((gets(&peer), gets(&rig.s3)), (0, 1));
        let s = rig.stats();
        let counted = [s.no_zone, s.other_zone, s.no_candidate];
        let mut want = [0, 0, 0];
        if let Some(slot) = want.get_mut(reason) {
            *slot = 1;
        }
        assert_eq!(counted, want, "{found:?}");
    }
}

// docs/specs/ebs-holder-routing AC-7
#[test]
fn a_miss_completes_while_the_named_lock_is_held() {
    let peer = store_with(&[SEG], LEN);
    let rig = rig("read-through-named", Some(source(true, Arc::clone(&peer))));
    let held = rig.copies.shared.named.lock().unwrap();
    let (tx, rx) = mpsc::sync_channel(1);
    let store = Arc::clone(&rig.store);
    let reader = std::thread::spawn(move || {
        tx.send(read(&*store, SEG, 500, 1_000)).ok();
    });
    let got = rx.recv_timeout(Duration::from_secs(5));
    drop(held);
    reader.join().unwrap();
    assert_eq!(
        got.expect("the miss never waits on Named"),
        body(LEN, 5)[500..1_500]
    );
}

// docs/specs/ebs-holder-routing AC-8
#[test]
fn the_stats_name_every_count() {
    let stats = ReadStats {
        asked: 1,
        hits: 2,
        bytes: 3,
        not_found: 4,
        busy: 5,
        timed_out: 6,
        failed: 7,
        cooling: 8,
        no_zone: 9,
        other_zone: 10,
        no_candidate: 11,
        shadow: 12,
        packs: 13,
        long: 14,
        crossing: 15,
        large_asked: 16,
        large_hits: 17,
        large_timed_out: 18,
    };
    assert_eq!(
        stats.json(),
        "{\"asked\":1,\"hits\":2,\"bytes\":3,\"s3_gets_avoided\":2,\"not_found\":4,\"busy\":5,\"timed_out\":6,\"failed\":7,\"cooling\":8,\"no_zone\":9,\"other_zone\":10,\"no_candidate\":11,\"shadow\":12,\"packs\":13,\"long\":14,\"crossing\":15,\"large_asked\":16,\"large_hits\":17,\"large_timed_out\":18}"
    );
}

// docs/specs/ebs-holder-routing AC-3 (code reviews)
#[test]
fn a_foreground_miss_never_keeps_the_copier_from_the_peer() {
    let peer = store_with(&[], LEN);
    let rig = rig("read-through-apart", Some(source(true, Arc::clone(&peer))));
    rig.read_checked(SEG);
    assert_eq!(rig.stats().not_found, 1);
    let peers = &rig.copies.shared.peers;
    assert!(
        !peers.missed("p1", "logs/3", Instant::now()),
        "the copier still asks"
    );
}

#[test]
fn the_callers_own_refusal_does_not_cool_the_peer() {
    let peer = store_with(&[SEG], LEN);
    let rig = rig(
        "read-through-refused",
        Some(source(true, Arc::clone(&peer))),
    );
    let range = ByteRange::From {
        start: 0,
        len: 1_000,
    };
    let refused = rig
        .store
        .get(SEG, range, &mut [0u8; 4096], &mut |_: &[u8]| {
            Err(oss_blob::BlobError::Protocol("caller gave up"))
        });
    assert!(refused.is_err());
    assert_eq!(gets(&rig.s3), 0);
    rig.read_checked(SEG);
    assert_eq!(gets(&peer), 2, "the peer is asked again");
    let stats = rig.stats();
    assert_eq!((stats.failed, stats.cooling, stats.hits), (0, 0, 1));
}

// docs/specs/ebs-holder-routing AC-9
#[test]
fn switching_off_stops_peer_calls_at_the_next_miss() {
    let peer = store_with(&[SEG], LEN);
    let source = Arc::new(source(true, Arc::clone(&peer)));
    let dir = TempDir::new("read-through-switch");
    let s3 = store_with(&[SEG], LEN);
    let copies = start(&dir, &s3, 1 << 20, 100);
    assert!(copies.set_peer_source(Arc::clone(&source) as Arc<dyn PeerSource>));
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    assert_eq!(read(&*store, SEG, 0, 100), body(LEN, 5)[..100]);
    assert_eq!((gets(&peer), gets(&s3)), (1, 0));
    source.on.store(false, Ordering::Relaxed);
    assert_eq!(read(&*store, SEG, 0, 100), body(LEN, 5)[..100]);
    assert_eq!((gets(&peer), gets(&s3)), (1, 1));
}

// docs/specs/ebs-holder-routing AC-4 (code reviews)
#[test]
fn a_slow_not_found_cools_the_shard_alone_not_the_peer() {
    let peer = store_with(&[OTHER], LEN);
    peer.set_latency(
        S3Op::GetRange,
        Latency::fixed(READ_DEADLINE + Duration::from_millis(5)),
    );
    let rig = rig(
        "read-through-slow-miss",
        Some(source(true, Arc::clone(&peer))),
    );
    rig.read_checked(SEG);
    rig.read_checked(OTHER);
    assert_eq!(
        (gets(&peer), gets(&rig.s3)),
        (2, 1),
        "the peer answers OTHER"
    );
    let stats = rig.stats();
    assert_eq!((stats.not_found, stats.timed_out, stats.hits), (1, 0, 1));
}

mod long;
