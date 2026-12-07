//! [`BlobReadHandler`]: answers peer blob reads from this node's local
//! copies.

use std::sync::Arc;

use oss_blob::{BlobError, BlobStore, ByteRange, FsStore};
use oss_mem::{MemoryBudget, Pool};
use oss_transport::actions::blob::{BlobReadRequest, BlobReadResponse};
use oss_transport::exception::RemoteException;
use oss_transport::server::{Handler, Request};
use oss_transport::stream::{Input, Output};

/// The buffer a local read streams through, at most.
const READ_BUFFER: usize = 64 << 10;

/// Answers `internal:serverless/copy/blob_read` from a local store, only
/// for keys under the copied prefixes (each ending in `/`). The bytes stream
/// from the file into the answer, reserved from the transport pool first. Any other key answers not found and
/// is never read, so a peer cannot read a manifest, a register or anything
/// outside the copies.
pub struct BlobReadHandler {
    local: Arc<FsStore>,
    prefixes: Vec<String>,
    budget: MemoryBudget,
}

impl BlobReadHandler {
    /// Serves keys under `prefixes` from `local`, reserving each answer
    /// from `budget`'s transport pool.
    #[must_use]
    pub fn new(local: Arc<FsStore>, prefixes: Vec<String>, budget: MemoryBudget) -> Self {
        Self {
            local,
            prefixes,
            budget,
        }
    }

    /// Whether `key` is under a copied prefix. A prefix counts only when
    /// it ends in `/`, so `segments/` never serves `segmentsX/`.
    fn served(&self, key: &str) -> bool {
        self.prefixes
            .iter()
            .any(|p| p.ends_with('/') && key.starts_with(p.as_str()))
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
        if !self.served(&ask.key) {
            return Self::write(BlobReadResponse::NotFound, out);
        }
        let object_len = match self.local.head(&ask.key) {
            Ok(Some(meta)) => meta.len,
            // A key the store cannot name (`..`, an empty part) holds nothing.
            Ok(None) | Err(BlobError::InvalidArgument(_)) => {
                return Self::write(BlobReadResponse::NotFound, out);
            }
            Err(_) => return Err(Self::unavailable()),
        };
        if ask.len == 0 {
            return Self::write(
                BlobReadResponse::Found {
                    object_len,
                    bytes: &[],
                },
                out,
            );
        }
        if ask.start >= object_len {
            return Self::write(BlobReadResponse::PastEnd { object_len }, out);
        }
        let n = u64::from(ask.len).min(object_len.saturating_sub(ask.start));
        let len = usize::try_from(n).unwrap_or(usize::MAX);
        let scratch = len.min(READ_BUFFER);
        // The answer grows in the server's message while this runs; what
        // the server copies after it returns is bounded by its workers.
        let _held = self
            .budget
            .try_reserve(Pool::Transport, len.saturating_add(scratch))
            .map_err(|_| RemoteException::status("blob read over budget", "TOO_MANY_REQUESTS"))?;
        // ALLOC: the read buffer, at most READ_BUFFER, reserved above.
        let mut buf = vec![0u8; scratch];
        let header = |out: &mut Output<'_>| -> Result<(), oss_transport::error::WireError> {
            out.byte(0)?;
            out.vlong(i64::try_from(object_len).unwrap_or(i64::MAX))?;
            out.count(len)
        };
        header(out).map_err(|_| Self::unavailable())?;
        let range = ByteRange::From {
            start: ask.start,
            len: n,
        };
        let mut sent = 0u64;
        let read = self
            .local
            .get(&ask.key, range, &mut buf, &mut |chunk: &[u8]| {
                sent = sent.saturating_add(chunk.len() as u64);
                if sent > n {
                    return Err(BlobError::Stream("local copy grew while read"));
                }
                out.bytes(chunk)
                    .map_err(|_| BlobError::Stream("blob read answer"))
            });
        // The server drops a message whose handler failed, so a partial
        // answer never leaves this node.
        match read {
            Ok(got) if got.bytes == n && got.object_len == object_len => Ok(()),
            _ => Err(Self::unavailable()),
        }
    }
}
