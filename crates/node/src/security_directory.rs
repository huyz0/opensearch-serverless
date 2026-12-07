//! Stored users of a moved set, read by name with a bound on how often the
//! store is asked ([ADR 0190](../../../docs/adr/0190-sharded-security-directory-sets.md)).

use std::sync::{Arc, Mutex, MutexGuard};

use oss_coordinator::security::{Lookup, LookupError, User, UserSource};
use oss_meta::{Directory, MetaError};

use crate::security_state::Clock;

/// Store reads allowed at once.
pub(crate) const IN_FLIGHT: usize = 8;

/// A shard marker is at most this many bytes (64 names).
const MARKER_BYTES: usize = 64 * 1024;

/// A stored user document is at most this many bytes.
const DOC_BYTES: usize = 256 * 1024;

/// What the buffers and cache of one moved set reserve, in bytes.
pub(crate) const RESERVED_BYTES: usize = IN_FLIGHT * (MARKER_BYTES + DOC_BYTES) + CACHE_BYTES;

/// What the set's name cache may hold.
pub(crate) const CACHE_BYTES: usize = 8 << 20;

/// Reads a moved set allowed in a burst, and refilled a second.
const BURST: u64 = 64;
const PER_SECOND: u64 = 16;

struct Bucket {
    /// Tokens, in thousandths.
    milli: u64,
    at: u64,
}

struct Buffers {
    marker: Vec<u8>,
    doc: Vec<u8>,
}

/// The users of a moved set, as the snapshot's [`UserSource`]: a cached name
/// costs nothing; a cold one spends a token and a buffer pair, and a node out
/// of either refuses the lookup, so unknown names cannot drive store reads
/// faster than the refill, whatever the request rate.
pub(crate) struct DirectorySource {
    dir: Arc<Directory>,
    clock: Clock,
    bucket: Mutex<Bucket>,
    pool: Mutex<Vec<Buffers>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl DirectorySource {
    /// A source over `dir`; its buffers are taken here, so the caller has
    /// reserved [`RESERVED_BYTES`] first.
    pub(crate) fn new(dir: Arc<Directory>, clock: Clock) -> Self {
        let now = clock();
        Self {
            dir,
            clock,
            bucket: Mutex::new(Bucket {
                milli: BURST.saturating_mul(1000),
                at: now,
            }),
            // ALLOC: IN_FLIGHT buffer pairs for the life of the set, reserved by the caller.
            pool: Mutex::new(
                (0..IN_FLIGHT)
                    .map(|_| Buffers {
                        // ALLOC: see the pool.
                        marker: vec![0; MARKER_BYTES],
                        // ALLOC: see the pool.
                        doc: vec![0; DOC_BYTES],
                    })
                    // ALLOC: see the pool.
                    .collect(),
            ),
        }
    }

    fn take_token(&self, now: u64) -> bool {
        let mut b = lock(&self.bucket);
        let gained = now.saturating_sub(b.at).saturating_mul(PER_SECOND);
        b.milli = b
            .milli
            .saturating_add(gained)
            .min(BURST.saturating_mul(1000));
        b.at = now;
        if b.milli >= 1000 {
            b.milli = b.milli.saturating_sub(1000);
            true
        } else {
            false
        }
    }
}

fn parsed(bytes: &[u8]) -> Lookup {
    User::from_stored(bytes).map_or(Lookup::Failed(LookupError::Unavailable), Lookup::Found)
}

impl UserSource for DirectorySource {
    fn lookup(&self, name: &str) -> Lookup {
        let now = (self.clock)();
        if let Some(hit) = self.dir.peek(name, now) {
            return hit.map_or(Lookup::Absent, |bytes| parsed(&bytes));
        }
        let Some(mut bufs) = lock(&self.pool).pop() else {
            return Lookup::Failed(LookupError::Throttled);
        };
        if !self.take_token(now) {
            lock(&self.pool).push(bufs);
            return Lookup::Failed(LookupError::Throttled);
        }
        let found = self.dir.get(name, now, &mut bufs.marker, &mut bufs.doc);
        lock(&self.pool).push(bufs);
        match found {
            Ok(Some(bytes)) => parsed(&bytes),
            // A name that can never be stored is no user, not an outage.
            Ok(None) | Err(MetaError::InvalidDocName(_)) => Lookup::Absent,
            Err(_) => Lookup::Failed(LookupError::Unavailable),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bucket_allows_a_burst_then_the_refill_rate() {
        let now = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let n = Arc::clone(&now);
        let clock: Clock = Arc::new(move || n.load(std::sync::atomic::Ordering::SeqCst));
        let store: Arc<dyn oss_blob::BlobStore> = Arc::new(oss_blob::Emulator::new(1 << 20, 1));
        let dir = Arc::new(
            Directory::new(
                store,
                "",
                oss_format::DocKind::SecurityInternalUsers,
                1 << 20,
            )
            .unwrap(),
        );
        let source = DirectorySource::new(dir, clock);
        let granted = (0..100).filter(|_| source.take_token(0)).count();
        assert_eq!(granted, 64);
        now.store(1000, std::sync::atomic::Ordering::SeqCst);
        let granted = (0..100).filter(|_| source.take_token(1000)).count();
        assert_eq!(granted, 16, "one second refills sixteen");
    }
}
