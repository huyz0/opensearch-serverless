//! The miss cache's bounds and the slow-peer cut (docs/specs/ebs-peer-reads
//! AC-3, AC-5).

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::{BlobError, BlobResult, BlobStore, ByteRange, Emulator, S3Op, SliceSource};
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse};

use crate::peer_blob::{BlobPeer, PeerBlobStore};

use super::watched::{Blame, Watched, allowance};
use super::{MISSES_MAX, Misses};

#[test]
fn a_shard_miss_is_for_that_shard_and_a_peer_miss_for_every_shard() {
    let now = Instant::now();
    let later = now + Duration::from_secs(60);
    let mut misses = Misses::default();
    assert!(misses.note(("p1", Some("i/0")), later, now));
    assert!(misses.note(("p2", None), later, now));
    assert!(misses.missed("p1", "i/0", now));
    assert!(!misses.missed("p1", "i/1", now));
    assert!(misses.missed("p2", "i/0", now) && misses.missed("p2", "j/9", now));
    assert!(!misses.missed("p1", "i/0", later), "over at its time");
}

#[test]
fn a_full_cache_refuses_a_new_miss_until_one_has_run_out() {
    let now = Instant::now();
    let soon = now + Duration::from_secs(1);
    let later = now + Duration::from_secs(60);
    let mut misses = Misses::default();
    for i in 0..MISSES_MAX {
        let until = if i == 0 { soon } else { later };
        assert!(misses.note(("p", Some(&format!("i/{i}"))), until, now));
    }
    assert!(
        !misses.note(("q", None), later, now),
        "full of live entries"
    );
    assert!(!misses.missed("q", "i/0", now));
    // Once one has run out, a sweep makes room for the next.
    assert!(misses.note(("q", None), later, soon));
    assert!(misses.missed("q", "x/0", soon));
    assert_eq!(misses.count, MISSES_MAX);
}

fn get_through(watched: &Watched, len: u64) -> Result<u64, BlobError> {
    watched.arm(len);
    let mut buf = [0u8; 1024];
    let mut got = 0u64;
    watched
        .get(
            "seg/a",
            ByteRange::From { start: 0, len },
            &mut buf,
            &mut |c: &[u8]| {
                got = got.saturating_add(c.len() as u64);
                Ok(())
            },
        )
        .map(|_| got)
}

fn peer() -> Arc<Emulator> {
    let peer = Arc::new(Emulator::new(1 << 20, 3));
    peer.put(
        "seg/a",
        &mut SliceSource::new(&[7u8; 8192]),
        &mut [0u8; 4096],
    )
    .unwrap();
    peer
}

#[test]
fn a_peer_in_time_is_answered_and_its_failure_is_its_own() {
    let peer = peer();
    let watched = Watched::new(Arc::clone(&peer) as Arc<dyn BlobStore>);
    assert_eq!(get_through(&watched, 8192), Ok(8192));
    assert_eq!(watched.blame(), Blame::Answered);
    peer.fail_next(S3Op::GetRange, 1);
    assert!(get_through(&watched, 8192).is_err());
    assert_eq!(watched.blame(), Blame::Peer);
}

/// A peer that answers every chunk of an 8 KiB blob after `each`.
struct Sluggish {
    each: Duration,
}

impl BlobPeer for Sluggish {
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        std::thread::sleep(self.each);
        let bytes = [7u8; 8192];
        let start = usize::try_from(ask.start).unwrap().min(8192);
        let end = start.saturating_add(ask.len as usize).min(8192);
        answer(BlobReadResponse::Found {
            object_len: 8192,
            bytes: &bytes[start..end],
        })
    }
}

// docs/specs/ebs-peer-reads AC-5
#[test]
fn a_peer_that_answers_each_chunk_in_time_but_the_extent_too_slowly_is_cut() {
    // Eight 1 KiB chunks, each well within a call's deadline, twice the
    // extent's allowance in all.
    let each = allowance(8192) / 4;
    let store = PeerBlobStore::new(Arc::new(Sluggish { each }));
    let watched = Watched::new(Arc::new(store) as Arc<dyn BlobStore>);
    let started = Instant::now();
    assert_eq!(get_through(&watched, 8192), Err(BlobError::Unavailable));
    assert_eq!(watched.blame(), Blame::Slow);
    let took = started.elapsed();
    assert!(took < allowance(8192) + each * 2, "{took:?}");
}

#[test]
fn time_spent_writing_here_is_not_the_peers() {
    let peer = peer();
    let watched = Watched::new(Arc::clone(&peer) as Arc<dyn BlobStore>);
    watched.arm(8192);
    let mut buf = [0u8; 1024];
    // A sink slower than the allowance, as a slow pace would be.
    let slow_sink = allowance(8192) / 4;
    let got = watched.get(
        "seg/a",
        ByteRange::From {
            start: 0,
            len: 8192,
        },
        &mut buf,
        &mut |_: &[u8]| {
            std::thread::sleep(slow_sink);
            Ok(())
        },
    );
    assert!(got.is_ok());
    assert_eq!(watched.blame(), Blame::Answered);
}

#[test]
fn the_allowance_is_the_first_byte_and_the_extent_at_the_floor_rate() {
    assert_eq!(allowance(0), super::FIRST_BYTE);
    assert_eq!(
        allowance(super::MIN_PEER_RATE),
        super::FIRST_BYTE + Duration::from_secs(1)
    );
}
