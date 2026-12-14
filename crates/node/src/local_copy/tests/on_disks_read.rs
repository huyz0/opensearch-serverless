//! Reads of a shard on node disks (docs/specs/ebs-accept EA-iv, AC-7):
//! holders only, never the store below, in calls of at most 1 MiB, carried
//! on across extents and holders, cooled holders asked last, and a typed
//! retryable failure when none answers.

// ARITH: test sizes are small; an overflow panics the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use oss_blob::{BlobError, BlobResult, BlobStore, ByteRange, Emulator, S3Op};
use oss_testkit::TempDir;
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse};

use super::{body, start};
use crate::local_copy::{
    LocalCopies, MAX_READ_THROUGH, NoPeer, OlderCommit, OnDisksReadStats, OpenedOnDisks, Peer,
    PeerSource, ReadPeers, SHARD_COOL_FOR,
};
use crate::peer_blob::{BlobPeer, PeerBlobStore, call_allowance};

/// A blob of shard 3 of index `logs` (uuid `u1`).
const SEG: &str = "segments/logs#u1#3/t=1/b1";
/// The same shard's blob under another uuid (the index recreated).
const RECREATED: &str = "segments/logs#u2#3/t=1/b1";
/// The blob's length: past three peer calls.
const LEN: usize = (3 << 20) + 5_000;

/// What a holder does with each read.
#[derive(Clone, Copy)]
enum Holds {
    /// Bytes `from..to` of the blob, as one extent.
    Range(usize, usize),
    /// Two touching extents, `0..at` and `at..LEN`: each answer stops at
    /// its extent's end, as the serving handler does.
    Split(usize),
    /// Fails every call on the transport.
    Down,
}

/// A holder over the transport, as the serving handler answers.
struct Holder {
    holds: Holds,
    body: Arc<Vec<u8>>,
    calls: AtomicU64,
    longest: AtomicU64,
    /// Fails every call on the transport from now on.
    down: AtomicBool,
    /// Each call's (length, allowance).
    asked: Mutex<Vec<(u32, Duration)>>,
}

impl Holder {
    fn new(holds: Holds, body: &Arc<Vec<u8>>) -> Arc<Self> {
        Arc::new(Self {
            holds,
            body: Arc::clone(body),
            calls: AtomicU64::new(0),
            longest: AtomicU64::new(0),
            down: AtomicBool::new(false),
            asked: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> u64 {
        self.calls.load(Ordering::Relaxed)
    }
}

impl BlobPeer for Holder {
    fn read_within(
        &self,
        ask: &BlobReadRequest,
        within: Duration,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        self.asked.lock().unwrap().push((ask.len, within));
        self.read(ask, answer)
    }

    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        self.longest
            .fetch_max(u64::from(ask.len), Ordering::Relaxed);
        let start = usize::try_from(ask.start).unwrap();
        if self.down.load(Ordering::Relaxed) {
            return Err(BlobError::Unavailable);
        }
        let (from, to) = match self.holds {
            Holds::Down => return Err(BlobError::Unavailable),
            Holds::Range(from, to) => (from, to),
            Holds::Split(at) if start < at => (0, at),
            Holds::Split(at) => (at, LEN),
        };
        if ask.key != SEG || start < from || start >= to {
            return answer(BlobReadResponse::NotFound);
        }
        let end = (start + ask.len as usize).min(to);
        answer(BlobReadResponse::Found {
            object_len: to as u64,
            bytes: &self.body[start..end],
        })
    }
}

/// Names the holders in order for every shard; reads are off, as a node
/// with `peer_reads` off has them, except where the shard is on disks.
struct Source {
    holders: Vec<(String, Arc<Holder>)>,
}

impl PeerSource for Source {
    fn peers(&self, _shard: &str) -> Result<Vec<Peer>, NoPeer> {
        Err(NoPeer::Off)
    }

    fn read_peers(&self, _shard: &str) -> Result<ReadPeers, NoPeer> {
        Ok(ReadPeers {
            on: false,
            ids: self.holders.iter().map(|(id, _)| id.clone()).collect(),
        })
    }

    fn on_disks_store(&self, id: &str) -> Option<Arc<dyn BlobStore>> {
        let (_, holder) = self.holders.iter().find(|(h, _)| h == id)?;
        let peer = Arc::clone(holder) as Arc<dyn BlobPeer>;
        Some(Arc::new(PeerBlobStore::pieces(peer)) as Arc<dyn BlobStore>)
    }
}

struct Rig {
    _dir: TempDir,
    s3: Arc<Emulator>,
    copies: Arc<LocalCopies>,
    store: Arc<dyn BlobStore>,
    body: Arc<Vec<u8>>,
}

fn rigged(name: &str, holds: &[Holds]) -> (Rig, Vec<Arc<Holder>>) {
    let dir = TempDir::new(name);
    let s3 = Arc::new(Emulator::new(64 << 20, 3));
    let copies = start(&dir, &s3, 1 << 20, 100);
    let body = Arc::new(body(LEN, 7));
    let holders: Vec<Arc<Holder>> = holds.iter().map(|h| Holder::new(*h, &body)).collect();
    let named = holders
        .iter()
        .enumerate()
        .map(|(i, h)| (format!("h{i}"), Arc::clone(h)))
        .collect();
    assert!(copies.set_peer_source(Arc::new(Source { holders: named })));
    copies.opened_on_disks(
        "logs/3",
        Some(OpenedOnDisks {
            uuid: "u1".into(),
            writer: None,
            holders: Box::default(),
        }),
    );
    let store = copies.reader_store(Arc::clone(&s3) as Arc<dyn BlobStore>);
    let rig = Rig {
        _dir: dir,
        s3,
        copies,
        store,
        body,
    };
    (rig, holders)
}

impl Rig {
    fn read(&self, key: &str, start: usize, len: usize) -> BlobResult<Vec<u8>> {
        let mut out = Vec::new();
        self.store.get(
            key,
            ByteRange::From {
                start: start as u64,
                len: len as u64,
            },
            &mut [0u8; 4096],
            &mut |c: &[u8]| {
                out.extend_from_slice(c);
                Ok(())
            },
        )?;
        Ok(out)
    }

    fn s3_requests(&self) -> u64 {
        self.s3.meter().total()
    }

    fn stats(&self) -> OnDisksReadStats {
        self.copies.on_disks_read_stats().unwrap_or_default()
    }
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_read_is_served_by_a_holder_in_calls_of_at_most_a_mib_and_never_from_the_store_below() {
    let (rig, holders) = rigged("on-disks-read", &[Holds::Range(0, LEN)]);
    let got = rig.read(SEG, 1_000, LEN - 1_000).expect("read");
    assert_eq!(got, rig.body[1_000..]);
    assert_eq!(holders[0].calls(), 4, "3 MiB and more in calls of 1 MiB");
    assert_eq!(holders[0].longest.load(Ordering::Relaxed), MAX_READ_THROUGH);
    assert_eq!(
        rig.s3_requests(),
        0,
        "read through whatever peer_reads says"
    );
    let stats = rig.stats();
    assert_eq!(
        (stats.reads, stats.calls, stats.bytes),
        (1, 4, (LEN - 1_000) as u64)
    );
    // Each call waits as long as its own length allows.
    let asked = holders[0].asked.lock().unwrap().clone();
    assert_eq!(asked.len(), 4);
    for (len, within) in asked {
        assert_eq!(within, call_allowance(u64::from(len)), "{len}");
    }
    assert!(call_allowance(1 << 20) > call_allowance(4_000));
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_read_carries_on_across_extents_and_from_one_holder_to_the_next() {
    // One holder with two touching extents: asked again where the first ends.
    let (rig, holders) = rigged("on-disks-split", &[Holds::Split(100_000)]);
    let got = rig.read(SEG, 90_000, 20_000).expect("read");
    assert_eq!(got, rig.body[90_000..110_000]);
    assert_eq!(holders[0].calls(), 2);
    assert_eq!(rig.stats().carried, 1);
    // Two holders, each with half: the second carries on from the byte the
    // first's extent ended at.
    let (rig, holders) = rigged(
        "on-disks-two",
        &[Holds::Range(0, 100_000), Holds::Range(100_000, LEN)],
    );
    let got = rig.read(SEG, 90_000, 20_000).expect("read");
    assert_eq!(got, rig.body[90_000..110_000]);
    assert_eq!((holders[0].calls(), holders[1].calls()), (2, 1));
    assert_eq!(rig.s3_requests(), 0);
}

// docs/specs/ebs-accept AC-7
#[test]
fn with_no_holder_answering_the_read_fails_retryably_never_as_not_found_and_never_below() {
    let (rig, holders) = rigged("on-disks-none", &[Holds::Range(0, 10), Holds::Down]);
    let failed = rig.read(SEG, 500, 1_000);
    assert_eq!(failed, Err(BlobError::NoHolder));
    assert_eq!(
        (holders[0].calls(), holders[1].calls()),
        (1, 1),
        "every holder asked"
    );
    assert_eq!(rig.s3_requests(), 0, "never the store below");
    assert_eq!(rig.stats().unanswered, 1);
    // One holder did not hold it: not every failure was the transport's, so
    // the shard does not cool and the next read asks again.
    assert_eq!(rig.read(SEG, 500, 1_000), Err(BlobError::NoHolder));
    assert_eq!(holders[1].calls(), 2);
    assert_eq!(rig.stats().cooling, 0);
}

// docs/specs/ebs-accept AC-7
#[test]
fn when_every_holder_fails_on_the_transport_the_shard_cools_and_reads_fail_at_once() {
    let (rig, holders) = rigged("on-disks-down", &[Holds::Down, Holds::Down]);
    assert_eq!(rig.read(SEG, 0, 1_000), Err(BlobError::NoHolder));
    assert_eq!(rig.read(SEG, 0, 1_000), Err(BlobError::NoHolder));
    assert_eq!((holders[0].calls(), holders[1].calls()), (1, 1), "cooling");
    let stats = rig.stats();
    assert_eq!((stats.unanswered, stats.cooling), (1, 1));
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_holder_cooling_after_a_miss_is_asked_last_not_skipped() {
    let (rig, holders) = rigged("on-disks-cooled", &[Holds::Down, Holds::Range(0, LEN)]);
    assert_eq!(rig.read(SEG, 0, 1_000).expect("read"), rig.body[..1_000]);
    assert_eq!((holders[0].calls(), holders[1].calls()), (1, 1));
    // h0 failed, so it cools: h1 is asked first now.
    assert_eq!(rig.read(SEG, 0, 1_000).expect("read"), rig.body[..1_000]);
    assert_eq!((holders[0].calls(), holders[1].calls()), (1, 2));
    // h1 down too: the cooled h0 is still asked, after h1.
    holders[1].down.store(true, Ordering::Relaxed);
    assert_eq!(rig.read(SEG, 0, 1_000), Err(BlobError::NoHolder));
    assert_eq!((holders[0].calls(), holders[1].calls()), (2, 3));
    // The only holder, cooling for the blob after a miss, is still asked.
    let (rig, holders) = rigged("on-disks-only-cooled", &[Holds::Range(0, 10)]);
    assert!(rig.read(SEG, 500, 10).is_err());
    assert!(rig.read(SEG, 500, 10).is_err());
    assert_eq!(
        holders[0].calls(),
        2,
        "the only holder, cooling, still asked"
    );
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_holder_that_served_a_reads_bytes_to_its_extents_end_is_not_cooled_for_the_blob() {
    let (rig, holders) = rigged(
        "on-disks-carry-miss",
        &[Holds::Range(0, 100_000), Holds::Range(0, LEN)],
    );
    let got = rig.read(SEG, 90_000, 20_000).expect("read");
    assert_eq!(got, rig.body[90_000..110_000]);
    assert_eq!((holders[0].calls(), holders[1].calls()), (2, 1));
    // h0 still comes first for the blob's next read.
    assert_eq!(rig.read(SEG, 0, 1_000).expect("read"), rig.body[..1_000]);
    assert_eq!((holders[0].calls(), holders[1].calls()), (3, 1));
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_failure_of_the_callers_sink_comes_back_as_it_is_and_blames_no_holder() {
    let (rig, holders) = rigged(
        "on-disks-sink",
        &[Holds::Range(0, LEN), Holds::Range(0, LEN)],
    );
    let failed = rig.store.get(
        SEG,
        ByteRange::From { start: 0, len: 10 },
        &mut [0u8; 4096],
        &mut |_: &[u8]| Err(BlobError::Stream("sent more than asked")),
    );
    assert_eq!(failed, Err(BlobError::Stream("sent more than asked")));
    assert_eq!((holders[0].calls(), holders[1].calls()), (1, 0));
    let stats = rig.stats();
    assert_eq!((stats.missed, stats.unanswered, stats.cooling), (0, 0, 0));
    assert_eq!(rig.read(SEG, 0, 10).expect("read"), rig.body[..10]);
    assert_eq!(holders[0].calls(), 2, "h0 not cooled");
}

// docs/specs/ebs-accept AC-7
#[test]
fn a_whole_read_is_refused_and_another_uuids_blob_reads_as_before() {
    let (rig, holders) = rigged("on-disks-whole", &[Holds::Range(0, LEN)]);
    let whole = rig
        .store
        .get(SEG, ByteRange::Full, &mut [0u8; 4096], &mut |_: &[u8]| {
            Ok(())
        });
    assert!(
        matches!(whole, Err(BlobError::InvalidArgument(_))),
        "{whole:?}"
    );
    assert_eq!(rig.stats().whole, 1);
    // The index recreated under the name in the object store: its blob is
    // not this shard's, and goes below (here, a store without it).
    assert_eq!(rig.read(RECREATED, 0, 10), Err(BlobError::NotFound));
    assert_eq!(rig.s3.meter().count(S3Op::GetRange), 1);
    assert_eq!(holders[0].calls(), 0);
}

// docs/specs/ebs-accept AC-7 (EA-vi-e)
#[test]
fn searches_that_lost_an_older_commit_are_counted_apart_from_unanswered_reads() {
    let (rig, _holders) = rigged("on-disks-older", &[Holds::Down]);
    assert_eq!(rig.read(SEG, 0, 10), Err(BlobError::NoHolder));
    assert_eq!(rig.stats().older_unanswered, 0, "a read is not a search");
    for what in [
        OlderCommit::Unanswered,
        OlderCommit::Answered,
        OlderCommit::Unanswered,
    ] {
        rig.copies.note_older_commit(what);
    }
    let stats = rig.stats();
    assert_eq!(
        (
            stats.unanswered,
            stats.older_unanswered,
            stats.retry_answered
        ),
        (1, 2, 1)
    );
    assert!(
        stats
            .json()
            .contains("\"older_unanswered\":2,\"retry_answered\":1"),
        "{}",
        stats.json()
    );
}

// docs/specs/ebs-accept AC-7 (EA-vi-e)
#[test]
fn a_shard_looks_for_a_newer_commit_once_a_second_not_on_every_failed_search() {
    let (rig, _holders) = rigged("on-disks-due", &[Holds::Down]);
    assert!(rig.copies.older_retry_due("logs/3"));
    assert!(!rig.copies.older_retry_due("logs/3"), "asked just now");
    assert!(rig.copies.older_retry_due("logs/4"), "another shard");
    std::thread::sleep(SHARD_COOL_FOR + Duration::from_millis(50));
    assert!(rig.copies.older_retry_due("logs/3"));
}
