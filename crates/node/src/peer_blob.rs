//! Copying blobs from a peer's local copies over the node transport
//! (`internal:serverless/copy/blob_read`, docs/specs/peer-blob-copy).
//!
//! [`PeerBlobStore`] is a read-only [`BlobStore`] over one peer, so the
//! relay copier copies from a peer as it copies from S3.
//! [`BlobReadHandler`] answers the action from this node's local copies.

mod handler;
#[cfg(feature = "writer")]
mod transport;

#[cfg(feature = "writer")]
pub use transport::TimedPeer;

pub use handler::BlobReadHandler;

use std::sync::Arc;

use oss_blob::store::{check_buf, check_key};
use oss_blob::{
    BlobError, BlobResult, BlobStore, ByteRange, ChunkSink, ChunkSource, CreateOutcome, GetOutcome,
    ListPage, Meter, ObjectMeta, RegisterRead, S3Op, SwapOutcome,
};
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse, MAX_BLOB_READ_BYTES};

/// How long a node waits for one blob read answer.
pub const BLOB_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// One peer that answers blob reads.
pub trait BlobPeer: Send + Sync {
    /// Sends `ask` and hands the answer to `answer`, whose bytes borrow
    /// the reply.
    ///
    /// # Errors
    ///
    /// The call's failure, or `answer`'s error.
    fn read(
        &self,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()>;

    /// [`BlobPeer::read`], waiting at most `within` where the peer can
    /// bound its wait; others wait as [`BlobPeer::read`] does.
    ///
    /// # Errors
    ///
    /// As [`BlobPeer::read`].
    fn read_within(
        &self,
        ask: &BlobReadRequest,
        _within: std::time::Duration,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        self.read(ask, answer)
    }
}

/// Hands a transport reply to `answer`: no reply (the peer is gone, timed
/// out, busy, or does not know the action) is [`BlobError::Unavailable`],
/// and a reply that is not a blob read answer is a protocol error.
///
/// # Errors
///
/// As above, or `answer`'s error.
pub fn deliver(
    reply: Option<&[u8]>,
    asked: u32,
    answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
) -> BlobResult<()> {
    let reply = reply.ok_or(BlobError::Unavailable)?;
    let decoded = BlobReadResponse::read(&mut oss_transport::stream::Input::new(reply), asked)
        .map_err(|_| BlobError::Protocol("malformed peer blob read answer"))?;
    answer(decoded)
}

/// A read-only store over one peer's local copies. Its meter counts peer
/// calls (a GET chunk as a ranged GET, a length as a HEAD), never S3
/// requests.
pub struct PeerBlobStore {
    peer: Arc<dyn BlobPeer>,
    meter: Meter,
    /// Asks a range of at most [`MAX_BLOB_READ_BYTES`] in one call whatever
    /// the buffer, and answers a range its peer holds only part of as
    /// [`BlobError::InvalidRange`].
    one_call: bool,
    /// With `one_call`: a range the peer holds only part of answers the
    /// bytes it holds (fewer than asked, the caller carries on elsewhere),
    /// and each call waits [`call_allowance`] of its length.
    pieces: bool,
}

/// How long one call for `len` bytes may wait: the first byte's time, then
/// the slowest rate a peer may send at (the copier's allowance).
#[must_use]
pub const fn call_allowance(len: u64) -> std::time::Duration {
    let millis = len.saturating_mul(1_000) / crate::local_copy::MIN_PEER_RATE;
    crate::local_copy::FIRST_BYTE.saturating_add(std::time::Duration::from_millis(millis))
}

/// What a store over a peer is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerUse {
    /// The copier's: one call a buffer.
    Copy,
    /// A search's read that missed the local copies: one call of the whole
    /// range, at most 1 MiB ([`PeerBlobStore::one_call`]).
    Read,
    /// A search's read of a shard on node disks: calls of at most 1 MiB,
    /// each waiting as long as its length allows, the bytes of a part held
    /// delivered ([`PeerBlobStore::pieces`]).
    OnDisks,
    /// The copier's for a shard on node disks: one call a buffer, on the
    /// holders' copy lane, off their search slots.
    OnDisksCopy,
}

impl PeerUse {
    /// The transport lane the use's calls take: the copy lane for the
    /// copier of a shard on node disks, the search lane for the rest.
    #[must_use]
    pub const fn lane(self) -> Option<(&'static str, &'static str)> {
        match self {
            Self::OnDisksCopy => Some(oss_transport::actions::blob::COPY_READ_LANE_HEADER),
            Self::Copy | Self::Read | Self::OnDisks => None,
        }
    }
}

impl PeerBlobStore {
    /// The store a peer is read through for `using`.
    #[must_use]
    pub fn for_use(peer: Arc<dyn BlobPeer>, using: PeerUse) -> Self {
        match using {
            PeerUse::Copy | PeerUse::OnDisksCopy => Self::new(peer),
            PeerUse::Read => Self::one_call(peer),
            PeerUse::OnDisks => Self::pieces(peer),
        }
    }

    /// A store reading from `peer`, one call a buffer.
    #[must_use]
    pub fn new(peer: Arc<dyn BlobPeer>) -> Self {
        Self {
            peer,
            meter: Meter::new(),
            one_call: false,
            pieces: false,
        }
    }

    /// A [`Self::one_call`] store whose part-held range answers the bytes
    /// its peer holds, each call waiting [`call_allowance`] of its length:
    /// a read of a shard on node disks carries on from where one holder's
    /// extent ends.
    #[must_use]
    pub fn pieces(peer: Arc<dyn BlobPeer>) -> Self {
        Self {
            pieces: true,
            ..Self::one_call(peer)
        }
    }

    /// A store reading from `peer` in one call a range of at most
    /// [`MAX_BLOB_READ_BYTES`], whatever the caller's buffer: the whole
    /// answer arrives in the transport's reserved frame before the sink
    /// sees a byte, so a failed call leaves the caller free to read
    /// elsewhere. A range whose first byte the peer holds but whose end it
    /// does not (its extent ends first) is [`BlobError::InvalidRange`], not
    /// [`BlobError::NotFound`]: the peer may still hold the rest of the
    /// shard (docs/specs/ebs-holder-routing). A first byte it does not hold
    /// is [`BlobError::NotFound`], as from the copier's store.
    #[must_use]
    pub fn one_call(peer: Arc<dyn BlobPeer>) -> Self {
        Self {
            one_call: true,
            ..Self::new(peer)
        }
    }

    fn ask(
        &self,
        op: S3Op,
        ask: &BlobReadRequest,
        answer: &mut dyn FnMut(BlobReadResponse<'_>) -> BlobResult<()>,
    ) -> BlobResult<()> {
        self.meter.record(op);
        let result = if self.pieces {
            let within = call_allowance(u64::from(ask.len));
            self.peer.read_within(ask, within, answer)
        } else {
            self.peer.read(ask, answer)
        };
        if result.is_err() {
            self.meter.record_error();
        }
        result
    }
}

const READ_ONLY: BlobError = BlobError::Denied;

impl BlobStore for PeerBlobStore {
    fn meter(&self) -> &Meter {
        &self.meter
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        check_key(key)?;
        check_buf(buf)?;
        let max = u64::from(MAX_BLOB_READ_BYTES);
        let chunk = if self.one_call {
            max
        } else {
            u64::try_from(buf.len()).unwrap_or(u64::MAX).min(max)
        };
        let part_held = if self.one_call {
            BlobError::InvalidRange
        } else {
            BlobError::NotFound
        };
        if matches!(range, ByteRange::From { len: 0, .. }) {
            return Err(BlobError::InvalidArgument("a range of no bytes"));
        }
        let full = range == ByteRange::Full;
        let (mut at, wanted_end) = match range {
            ByteRange::Full => (0, u64::MAX),
            ByteRange::From { start, len } => (start, start.saturating_add(len)),
        };
        let mut object_len: Option<u64> = None;
        let mut delivered = 0u64;
        // ALLOC: one key a GET, reused for every chunk.
        let mut ask = BlobReadRequest {
            key: key.to_owned(),
            ..BlobReadRequest::default()
        };
        loop {
            let end = wanted_end.min(object_len.unwrap_or(u64::MAX));
            if object_len.is_some() && at >= end {
                break;
            }
            let want = chunk.min(end.saturating_sub(at));
            ask.start = at;
            ask.len = u32::try_from(want).unwrap_or(MAX_BLOB_READ_BYTES);
            let mut got = 0u64;
            self.ask(S3Op::GetRange, &ask, &mut |answer| match answer {
                BlobReadResponse::Found {
                    object_len: len,
                    bytes,
                } => {
                    if object_len.is_some_and(|held| held != len) {
                        return Err(BlobError::Protocol("peer blob length changed"));
                    }
                    // A start at or past the end is answered past-end; only
                    // an empty blob's whole GET may find no byte.
                    if at >= len && !(full && at == 0 && len == 0) {
                        return Err(BlobError::Protocol("peer found bytes past the end"));
                    }
                    // A peer's length is the end of the extent it holds,
                    // not the blob's: a range it holds only part of is one
                    // it does not hold.
                    if !full && len < wanted_end && !self.pieces {
                        return Err(part_held.clone());
                    }
                    object_len = Some(len);
                    let expected = want.min(len.saturating_sub(at));
                    got = bytes.len() as u64;
                    if got != expected {
                        return Err(BlobError::Protocol("peer sent other bytes than asked"));
                    }
                    // At most a buffer at a time, as the store's contract says.
                    for piece in bytes.chunks(buf.len().max(1)) {
                        sink.accept(piece)?;
                    }
                    Ok(())
                }
                BlobReadResponse::NotFound => Err(BlobError::NotFound),
                // A whole GET of an empty blob: no byte to send, no error.
                BlobReadResponse::PastEnd { object_len: 0 } if full && at == 0 => {
                    object_len = Some(0);
                    Ok(())
                }
                // Past the end after earlier chunks: the blob shrank.
                BlobReadResponse::PastEnd { .. } if object_len.is_some() => {
                    Err(BlobError::Protocol("peer blob length changed"))
                }
                // This handler answers a first byte it does not hold as not
                // found; a past-end answer comes from another peer version,
                // and is taken the same way by the read store.
                BlobReadResponse::PastEnd { .. } if self.one_call => Err(BlobError::NotFound),
                BlobReadResponse::PastEnd { .. } => Err(BlobError::InvalidRange),
            })?;
            at = at.saturating_add(got);
            delivered = delivered.saturating_add(got);
            if got == 0 {
                break;
            }
        }
        Ok(GetOutcome {
            object_len: object_len.unwrap_or(0),
            bytes: delivered,
        })
    }

    fn put(&self, _key: &str, _body: &mut dyn ChunkSource, _buf: &mut [u8]) -> BlobResult<()> {
        Err(READ_ONLY)
    }

    fn create_if_absent(
        &self,
        _key: &str,
        _body: &mut dyn ChunkSource,
        _buf: &mut [u8],
    ) -> BlobResult<CreateOutcome> {
        Err(READ_ONLY)
    }

    fn head(&self, key: &str) -> BlobResult<Option<ObjectMeta>> {
        check_key(key)?;
        let ask = BlobReadRequest {
            // ALLOC: one key a HEAD.
            key: key.to_owned(),
            ..BlobReadRequest::default()
        };
        let mut meta = None;
        let answered = self.ask(S3Op::Head, &ask, &mut |answer| match answer {
            BlobReadResponse::Found { object_len, .. } => {
                meta = Some(ObjectMeta { len: object_len });
                Ok(())
            }
            BlobReadResponse::NotFound => Ok(()),
            BlobReadResponse::PastEnd { .. } => Err(BlobError::Protocol(
                "peer answered a length ask past the end",
            )),
        });
        answered.map(|()| meta)
    }

    fn delete(&self, _key: &str) -> BlobResult<()> {
        Err(READ_ONLY)
    }

    fn delete_many(&self, _keys: &[&str]) -> BlobResult<()> {
        Err(READ_ONLY)
    }

    // LIST: refused, not issued: a peer is read by keys a manifest names.
    fn list_prefix(
        &self,
        _prefix: &str,
        _start_after: Option<&str>,
        _max_keys: usize,
        _visit: &mut dyn FnMut(&str, u64),
    ) -> BlobResult<ListPage> {
        Err(READ_ONLY)
    }

    // LIST: refused, not issued.
    fn list_children(
        &self,
        _prefix: &str,
        _start_after: Option<&str>,
        _max_children: usize,
        _visit: &mut dyn FnMut(&str),
    ) -> BlobResult<ListPage> {
        Err(READ_ONLY)
    }

    fn read_register(&self, _key: &str, _buf: &mut [u8]) -> BlobResult<Option<RegisterRead>> {
        Err(READ_ONLY)
    }

    fn swap_register(&self, _key: &str, _expected: u64, _value: &[u8]) -> BlobResult<SwapOutcome> {
        Err(READ_ONLY)
    }

    fn create_register(&self, _key: &str, _value: &[u8]) -> BlobResult<SwapOutcome> {
        Err(READ_ONLY)
    }

    fn delete_register(&self, _key: &str, _expected: u64) -> BlobResult<bool> {
        Err(READ_ONLY)
    }
}

#[cfg(test)]
mod tests;
