//! Reading many chunks of a record at once: a repair reads a lost node's
//! every chunk, and one read after another at an object store's latency
//! (20 to 30 ms) takes about 25 s for 1,024 chunks. The same reads run
//! [`PARALLEL`] at a time; the requests are the same.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::sync_channel;

use oss_blob::StateStore;
use oss_format::{HOLDINGS_CHUNKS, holding_index, holding_key, holdings_chunk_key};

use super::{Chunk, Holdings, HoldingsError, HoldingsResult, decode, load};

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

impl Holdings {
    /// Visits every shard `node`'s record names, by its name alone, for its
    /// repair: one read a chunk (two for a chunk past 64 KiB), no listing,
    /// several reads at once, a buffer each, in the order the reads end.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Refused`] for a bad base or node id; the store's
    /// error; a corrupt chunk.
    pub fn read(
        state: &dyn StateStore,
        base: &str,
        node: &str,
        visit: &mut dyn FnMut(&str),
    ) -> HoldingsResult<()> {
        Self::read_lines(state, base, node, &mut |key, _| visit(key))
    }

    /// Visits every line `node`'s record holds, as [`Holdings::read`]: each
    /// shard's name, with its index's name when recorded.
    ///
    /// # Errors
    ///
    /// As [`Holdings::read`].
    pub fn read_lines(
        state: &dyn StateStore,
        base: &str,
        node: &str,
        visit: &mut dyn FnMut(&str, Option<&str>),
    ) -> HoldingsResult<()> {
        Self::read_lines_of(state, base, node, 0..HOLDINGS_CHUNKS, visit)
    }

    /// [`Holdings::read_lines`] over `chunks` alone: one read a chunk,
    /// several at once, visited in the order the reads end.
    ///
    /// # Errors
    ///
    /// As [`Holdings::read`]; [`HoldingsError::Refused`] for a chunk past
    /// the record's.
    pub fn read_lines_of(
        state: &dyn StateStore,
        base: &str,
        node: &str,
        chunks: impl IntoIterator<Item = usize>,
        visit: &mut dyn FnMut(&str, Option<&str>),
    ) -> HoldingsResult<()> {
        // ALLOC: one key a chunk, at most HOLDINGS_CHUNKS.
        let keys = chunks
            .into_iter()
            .map(|chunk| holdings_chunk_key(base, node, chunk).map_err(HoldingsError::Refused))
            .collect::<HoldingsResult<Vec<String>>>()?;
        read_each(state, &keys, &mut |_, current| {
            for line in decode(&current)?.1 {
                visit(holding_key(line), holding_index(line));
            }
            Ok(())
        })?;
        Ok(())
    }
}
