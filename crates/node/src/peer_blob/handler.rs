//! [`BlobReadHandler`]: answers peer blob reads from this node's local
//! copies.

use std::sync::Arc;

use oss_blob::copy::{Extents, local_key};
use oss_blob::{BlobError, BlobStore, ByteRange, FsStore};
use oss_mem::{MemoryBudget, Pool};
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

/// The buffer a local read streams through, at most.
const READ_BUFFER: usize = 64 << 10;

/// The most an answer's header takes: a tag, a length and a count.
const ANSWER_HEADER: usize = 32;

/// Answers `internal:serverless/copy/blob_read` from the extents this
/// node holds locally. A read whose first byte no held extent holds answers
/// not found and reads nothing; one that runs past its extent's end stops
/// there, so a peer reads only copied shard bytes, never
/// a manifest, a register or another file. The answer's object length is
/// the end of the held extent, the most this node knows of the blob. The
/// bytes stream from the file into the answer, reserved from the transport
/// pool first.
pub struct BlobReadHandler {
    local: Arc<FsStore>,
    extents: Arc<Extents>,
    budget: MemoryBudget,
}

impl BlobReadHandler {
    /// Serves the extents `extents` holds from `local`, reserving each
    /// answer from `budget`'s transport pool.
    #[must_use]
    pub fn new(local: Arc<FsStore>, extents: Arc<Extents>, budget: MemoryBudget) -> Self {
        Self {
            local,
            extents,
            budget,
        }
    }

    fn unavailable() -> RemoteException {
        RemoteException::status("local copy read failed", "SERVICE_UNAVAILABLE")
    }

    fn write(answer: BlobReadResponse<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        answer
            .write(out)
            .map_err(|_| RemoteException::status("blob read answer", "INTERNAL_SERVER_ERROR"))
    }
}

impl Handler for BlobReadHandler {
    fn handle(&self, request: &Request<'_>, out: &mut Output<'_>) -> Result<(), RemoteException> {
        let ask = BlobReadRequest::read(&mut Input::new(request.message))
            .map_err(|_| RemoteException::status("malformed blob read", "BAD_REQUEST"))?;
        // The extent holding the first byte asked for; the answer stops at
        // its end, as a GET stops at an object's end.
        let Some((offset, extent_len)) = self.extents.covering(&ask.key, ask.start, 0) else {
            return Self::write(BlobReadResponse::NotFound, out);
        };
        let object_len = offset.saturating_add(extent_len);
        if ask.len == 0 {
            return Self::write(
                BlobReadResponse::Found {
                    object_len,
                    bytes: &[],
                },
                out,
            );
        }
        let n = u64::from(ask.len).min(object_len.saturating_sub(ask.start));
        let len = usize::try_from(n).unwrap_or(usize::MAX);
        let scratch = len.min(READ_BUFFER);
        // The answer grows in the server's message while this runs; what
        // the server copies after it returns is bounded by its workers.
        // The answer is held twice, in the message and then in the frame
        // the server copies it to; the message is sized once below, so it
        // never doubles while it grows.
        let _held = self
            .budget
            .try_reserve(
                Pool::Transport,
                len.saturating_mul(2)
                    .saturating_add(scratch)
                    .saturating_add(ANSWER_HEADER),
            )
            .map_err(|_| RemoteException::status("blob read over budget", "TOO_MANY_REQUESTS"))?;
        // ALLOC: the read buffer, at most READ_BUFFER, reserved above.
        let mut buf = vec![0u8; scratch];
        let header = |out: &mut Output<'_>| -> Result<(), oss_transport::error::WireError> {
            out.byte(0)?;
            out.vlong(i64::try_from(object_len).unwrap_or(i64::MAX))?;
            out.count(len)
        };
        out.reserve(len.saturating_add(ANSWER_HEADER))
            .map_err(|_| Self::unavailable())?;
        header(out).map_err(|_| Self::unavailable())?;
        let local = local_key(&ask.key, offset, extent_len);
        let range = ByteRange::From {
            start: ask.start.saturating_sub(offset),
            len: n,
        };
        let mut sent = 0u64;
        let read = self
            .local
            .get(&local, range, &mut buf, &mut |chunk: &[u8]| {
                sent = sent.saturating_add(chunk.len() as u64);
                if sent > n {
                    return Err(BlobError::Stream("local copy grew while read"));
                }
                out.bytes(chunk)
                    .map_err(|_| BlobError::Stream("blob read answer"))
            });
        // The server drops a message whose handler failed, so a partial
        // answer never leaves this node. A copy of the wrong length fails
        // too: its bytes are not the extent's.
        match read {
            Ok(got) if got.bytes == n && got.object_len == extent_len => Ok(()),
            _ => Err(Self::unavailable()),
        }
    }
}
