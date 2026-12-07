//! The thread that copies queued extents from S3 into the copy directory.

use std::sync::atomic::Ordering;
use std::sync::mpsc::Receiver;
use std::time::Instant;

use oss_blob::copy::Blob;
use oss_blob::{BlobError, FsStore, RelayCopier, ShardCopier};

use super::{Owned, Shared};

/// The buffer one copy streams through.
const COPY_BUFFER: usize = 64 << 10;

/// Copies each extent of each queued batch until the queue closes or the
/// copies stop. One extent's failure does not stop the others; it is not
/// queued again for a while, and only its first failure in a run of them
/// is logged.
pub(super) fn run(
    rx: &Receiver<Vec<Owned>>,
    copier: &RelayCopier,
    into: &FsStore,
    shared: &Shared,
) {
    // ALLOC: startup only, one copy buffer for the node's life.
    let mut buf = vec![0u8; COPY_BUFFER];
    let mut quiet = false;
    while let Ok(batch) = rx.recv() {
        for extent in &batch {
            if shared.stop.load(Ordering::Relaxed) {
                return;
            }
            let (key, offset, len) = extent;
            let blob = [Blob::extent(key, *offset, *len)];
            match copier.copy(&blob, into, &mut buf) {
                Ok(report) => {
                    let copied = u64::try_from(report.copied).unwrap_or(u64::MAX);
                    shared.copied.fetch_add(copied, Ordering::Relaxed);
                    shared.bytes.fetch_add(report.bytes, Ordering::Relaxed);
                    quiet = false;
                }
                Err(BlobError::CapacityExceeded) => {
                    shared.refused.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => {
                    shared.failed.fetch_add(1, Ordering::Relaxed);
                    shared.failed(extent, Instant::now());
                    if !quiet {
                        eprintln!(
                            "local copy of {key} at {offset}+{len} failed: {e}; later failures are counted, not logged, until a copy succeeds"
                        );
                        quiet = true;
                    }
                }
            }
        }
        shared.done();
    }
}
