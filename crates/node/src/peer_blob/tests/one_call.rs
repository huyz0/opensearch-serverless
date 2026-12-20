//! docs/specs/ebs-holder-routing: the read store asks a whole range of at
//! most 1 MiB in one call whatever the caller's buffer, hands it on a
//! buffer at a time, and tells a range held in part from one not held.

use super::*;
use crate::peer_blob::PeerUse;

fn calls(peer: &Peer) -> u32 {
    *peer.peer.calls.lock().unwrap()
}

#[test]
fn a_range_of_up_to_a_mebibyte_is_one_call_whatever_the_buffer() {
    let bytes = body(2 << 20, 3);
    let peer = peer_holding(&[("seg/a", bytes.clone())], 16 << 20);
    let store = PeerBlobStore::for_use(Arc::clone(&peer.peer) as Arc<dyn BlobPeer>, PeerUse::Read);
    let mut asked = 0;
    for (start, len) in [(0u64, 256u64 << 10), (5_000, 703_017), (1 << 20, 1 << 20)] {
        let range = ByteRange::From { start, len };
        let got = read_all(&store, "seg/a", range, 64 << 10).unwrap();
        let (a, b) = (start as usize, (start + len) as usize);
        assert_eq!(got, bytes[a..b]);
        asked += 1;
        assert_eq!(calls(&peer), asked, "one call for {len} bytes");
    }
    // The copier's store still asks a call a buffer.
    let copier = PeerBlobStore::for_use(Arc::clone(&peer.peer) as Arc<dyn BlobPeer>, PeerUse::Copy);
    let range = ByteRange::From {
        start: 0,
        len: 256 << 10,
    };
    read_all(&copier, "seg/a", range, 64 << 10).unwrap();
    assert_eq!(calls(&peer), asked + 4);
}

#[test]
fn a_range_held_in_part_is_an_invalid_range_and_feeds_nothing() {
    let peer = peer_holding(&[("seg/a", body(10_000, 1))], 16 << 20);
    let one = PeerBlobStore::one_call(Arc::clone(&peer.peer) as Arc<dyn BlobPeer>);
    let past = ByteRange::From {
        start: 9_000,
        len: 2_000,
    };
    let mut fed = 0usize;
    let got = one.get("seg/a", past, &mut [0u8; BUF], &mut |c: &[u8]| {
        fed += c.len();
        Ok(())
    });
    assert_eq!(got, Err(BlobError::InvalidRange));
    assert_eq!(fed, 0);
    // The copier's store calls it not found, as before.
    let copier = PeerBlobStore::new(Arc::clone(&peer.peer) as Arc<dyn BlobPeer>);
    assert_eq!(
        read_all(&copier, "seg/a", past, BUF),
        Err(BlobError::NotFound)
    );
    // A key the peer does not hold is not found for both.
    let other = ByteRange::From { start: 0, len: 10 };
    assert_eq!(
        read_all(&one, "seg/b", other, BUF),
        Err(BlobError::NotFound)
    );
}

/// Answers every read past the end, as another peer version might.
struct PastEnd;

impl BlobPeer for PastEnd {
    fn read(
        &self,
        _ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        answer(BlobReadResponse::PastEnd { object_len: 10 })
    }
}

#[test]
fn a_past_end_answer_is_not_found_to_the_read_store() {
    let range = ByteRange::From { start: 20, len: 10 };
    let one = PeerBlobStore::one_call(Arc::new(PastEnd));
    assert_eq!(
        read_all(&one, "seg/a", range, BUF),
        Err(BlobError::NotFound)
    );
    let copier = PeerBlobStore::new(Arc::new(PastEnd));
    assert_eq!(
        read_all(&copier, "seg/a", range, BUF),
        Err(BlobError::InvalidRange)
    );
}
