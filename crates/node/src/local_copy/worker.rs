//! The thread that copies queued extents into the copy directory, from a
//! peer that holds them when peer reads are on, else from S3. A shard on
//! node disks has no copy in S3: its extents come from peers only.

use std::sync::PoisonError;
use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use oss_blob::copy::{Extents, local_key};
use oss_blob::{BlobError, FsStore, RelayCopier, ShardCopier};

use super::{Batch, Owned, Shared, evict};

/// The buffer one copy from S3 streams through.
const COPY_BUFFER: usize = 64 << 10;

/// The buffer one copy from a peer streams through: a peer answers at most
/// this much a call, so an extent takes as few calls as it can.
const PEER_BUFFER: usize = oss_transport::actions::blob::MAX_BLOB_READ_BYTES as usize;

/// Copies each extent of each queued batch until the queue closes or the
/// copies stop. One extent's failure does not stop the others; it is not
/// queued again for a while, and only its first failure in a run of them
/// is logged. An extent no open shard names any more is skipped. One the
/// bounds refuse first makes room by letting go of extents no shard names,
/// then of the shards opened longest ago; refused, it is not queued again
/// for a while.
pub(super) fn run(
    rx: &Receiver<Batch>,
    copier: &RelayCopier,
    (into, extents): (&FsStore, &Extents),
    shared: &Shared,
) {
    // ALLOC: startup only, one copy buffer for the node's life.
    let mut buf = vec![0u8; COPY_BUFFER];
    // ALLOC: once a node, at the first batch a peer is asked for.
    let mut peer_buf: Vec<u8> = Vec::new();
    let mut quiet = false;
    while let Ok((shard, batch)) = rx.recv() {
        let peers = shared.peers.batch(&shard);
        if peers.any() && peer_buf.is_empty() {
            peer_buf = vec![0u8; PEER_BUFFER];
        }
        for (extent, files) in &batch {
            if shared.stop.load(Ordering::Relaxed) {
                return;
            }
            let (key, offset, len) = extent;
            let on_disks = shared.peers.copies_on_disks(&shard, key);
            if !named_now(shared, key, *offset, *len) {
                // The shard moved on, or was given up, since this was queued.
                shared.stale.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            // One copy of an extent at a time, with a holder's too.
            let _claim = shared.claim(extent);
            // Each file of the run checked against its own footer.
            let blob = shared.blob(extent, files);
            let mut attempt = || {
                // A peer that holds it first, S3 after (never for a shard
                // on node disks).
                shared
                    .peers
                    .copy((&peers, on_disks), &shard, blob, (into, &mut peer_buf))
                    .unwrap_or_else(|| {
                        if on_disks {
                            shared.peers.unserved_copy();
                            Err(BlobError::NoHolder)
                        } else {
                            copier.copy(&[blob], into, &mut buf)
                        }
                    })
            };
            let mut copied = attempt();
            if copied == Err(BlobError::CapacityExceeded)
                && evict::make_room(&shard, *len, (into, extents), shared)
            {
                copied = attempt();
            }
            match copied {
                Ok(report) => {
                    let copied = u64::try_from(report.copied).unwrap_or(u64::MAX);
                    shared.copied.fetch_add(copied, Ordering::Relaxed);
                    shared.bytes.fetch_add(report.bytes, Ordering::Relaxed);
                    quiet = false;
                    settle(extent, extents, into, shared);
                }
                Err(BlobError::CapacityExceeded) => {
                    shared.refused.fetch_add(1, Ordering::Relaxed);
                    shared.failed(extent, Instant::now());
                }
                Err(e) => {
                    let counter = if matches!(e, BlobError::Corrupt(_)) {
                        &shared.corrupt
                    } else {
                        &shared.failed
                    };
                    counter.fetch_add(1, Ordering::Relaxed);
                    shared.failed(extent, Instant::now());
                    if !quiet {
                        oss_obs::warn!(
                            "local copy failed; later failures are counted, not logged, until a copy succeeds",
                            key = key,
                            offset = *offset,
                            len = *len,
                            why = &e.to_string()
                        );
                        quiet = true;
                    }
                }
            }
        }
        shared.done();
    }
}

/// Whether an open shard names the extent `len` bytes from `offset` of
/// `key` now.
fn named_now(shared: &Shared, key: &str, offset: u64, len: u64) -> bool {
    shared
        .named
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .uses(key, offset, len)
}

/// After a copy, lets the extent go again if its shard moved on while it
/// was copied (the let-go then found no file to delete, and this one would
/// be held by nothing), or holds it again if it was named again since.
pub(super) fn settle(extent: &Owned, extents: &Extents, into: &FsStore, shared: &Shared) {
    let (key, offset, len) = extent;
    let named = shared.named.lock().unwrap_or_else(PoisonError::into_inner);
    if named.uses(key, *offset, *len) {
        // Let go and named again while it was copied: hold it again, or,
        // past the bounds, let the file go.
        if extents.covering(key, *offset, *len).is_some()
            || extents.hold(key, *offset, *len).is_ok()
        {
            return;
        }
    }
    extents.release(key, *offset, *len);
    drop(named);
    evict::delete_all(into, &[local_key(key, *offset, *len)], shared);
}
