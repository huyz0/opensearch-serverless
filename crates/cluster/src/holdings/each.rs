//! Reading many chunks of a record at once: a repair reads a lost node's
//! every chunk, and one read after another at an object store's latency
//! (20 to 30 ms) takes about 25 s for 1,024 chunks. The same reads run
//! [`PARALLEL`] at a time; the requests are the same.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;

use oss_blob::StateStore;

use super::{Chunk, HoldingsResult, load};

/// Chunks read at once.
pub(super) const PARALLEL: usize = 16;

/// Reads the registers at `keys`, [`PARALLEL`] at a time, handing each to
/// `take` with its place in `keys`, in the order the reads end. The first
/// error, a read's or `take`'s, stops the reads not yet started and is
/// returned.
pub(super) fn read_each(
    state: &dyn StateStore,
    keys: &[String],
    take: &mut dyn FnMut(usize, Chunk) -> HoldingsResult<()>,
) -> HoldingsResult<()> {
    let next = AtomicUsize::new(0);
    let stop = AtomicBool::new(false);
    let workers = PARALLEL.min(keys.len());
    // ALLOC: one slot a worker: at most PARALLEL chunks queued, one more a
    // worker waiting to send, and the one being taken (2 x PARALLEL + 1).
    let (tx, rx) = sync_channel::<(usize, HoldingsResult<Chunk>)>(workers.max(1));
    std::thread::scope(|scope| {
        for _ in 0..workers {
            let (tx, next, stop) = (tx.clone(), &next, &stop);
            scope.spawn(move || {
                // ALLOC: one read buffer a worker, at most the store's
                // `max_value`.
                let mut buf = Vec::new();
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(key) = keys.get(at) else { break };
                    if stop.load(Ordering::Relaxed) {
                        break;
                    }
                    if tx.send((at, load(state, key, &mut buf))).is_err() {
                        break;
                    }
                }
            });
        }
        drop(tx);
        let mut first = Ok(());
        for (at, read) in &rx {
            if let Err(e) = read.and_then(|chunk| take(at, chunk)) {
                stop.store(true, Ordering::Relaxed);
                first = Err(e);
                break;
            }
        }
        // Dropping the receiver ends any worker waiting to send.
        drop(rx);
        first
    })
}
