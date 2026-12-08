//! Stored users of a moved set, read by name with a bound on how often the
//! store is asked ([ADR 0190](../../../docs/adr/0190-sharded-security-directory-sets.md)).

use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use oss_blob::BlobStore;
use oss_coordinator::security::{Config, Kind, Lookup, LookupError, Source, User, UserSource};
use oss_doc::mapping::json::parse;
use oss_format::DocKind;
use oss_mem::{MemoryBudget, Pool, Reservation};
use oss_meta::{Directory, DocSetCache, MetaError};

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
    /// Tenants: only whether a name is stored matters.
    tenants: bool,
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
    pub(crate) fn new(dir: Arc<Directory>, tenants: bool, clock: Clock) -> Self {
        let now = clock();
        Self {
            dir,
            tenants,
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
            Ok(Some(_)) if self.tenants => Lookup::Found(User::default()),
            Ok(Some(bytes)) => parsed(&bytes),
            // A name that can never be stored is no user, not an outage.
            Ok(None) | Err(MetaError::InvalidDocName(_)) => Lookup::Absent,
            Err(_) => Lookup::Failed(LookupError::Unavailable),
        }
    }
}

/// What a refresh needs from its node.
pub(crate) struct MovingCtx<'a> {
    pub(crate) budget: &'a MemoryBudget,
    pub(crate) clock: &'a Clock,
}

/// What the flat set's snapshot is cached up to.
const FLAT_CACHE_BYTES: usize = 1 << 20;

/// One directory kind in a node's snapshot: its documents while the set is
/// flat, a by-name source once it has moved.
pub(crate) struct Moving {
    pub(crate) dir: Arc<Directory>,
    cache: DocSetCache,
    source: OnceLock<(Source, Reservation)>,
}

impl Moving {
    pub(crate) fn new(
        store: &Arc<dyn BlobStore>,
        base: &str,
        kind: DocKind,
    ) -> Result<Self, String> {
        let dir = Directory::new(Arc::clone(store), base, kind, CACHE_BYTES)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            dir: Arc::new(dir),
            cache: DocSetCache::with_budget(FLAT_CACHE_BYTES),
            source: OnceLock::new(),
        })
    }

    /// Adds this kind to `config`: the flat set's documents (one marker GET,
    /// and a GET for each changed document), or once the set has moved the
    /// root (one GET) and a source that looks names up.
    pub(crate) fn read(
        &self,
        kind: Kind,
        mut config: Config,
        ctx: &MovingCtx<'_>,
        marker: &mut [u8],
        doc: &mut [u8],
    ) -> Result<Config, MetaError> {
        if !self.dir.is_moved() {
            match self.dir.flat().snapshot(&self.cache, marker, doc) {
                Ok(snapshot) => {
                    for (name, bytes) in snapshot.docs() {
                        if let Ok(json) = parse(bytes) {
                            config.add(kind, name, &json);
                        }
                    }
                    return Ok(config);
                }
                Err(MetaError::Moved) => self.dir.note_moved(),
                Err(e) => return Err(e),
            }
        }
        self.dir.refresh(marker)?;
        if self.source.get().is_none() {
            let reserved = ctx
                .budget
                .try_reserve(Pool::RequestBodies, RESERVED_BYTES)
                .map_err(|_| {
                    MetaError::InvalidArgument("security directory memory is exhausted")
                })?;
            let source = DirectorySource::new(
                Arc::clone(&self.dir),
                kind == Kind::Tenants,
                Arc::clone(ctx.clock),
            );
            let _ = self.source.set((Source::new(Arc::new(source)), reserved));
        }
        let Some((source, _)) = self.source.get() else {
            return Ok(config);
        };
        Ok(if kind == Kind::Tenants {
            config.with_tenant_source(source.clone())
        } else {
            config.with_source(source.clone())
        })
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
        let source = DirectorySource::new(dir, false, clock);
        let granted = (0..100).filter(|_| source.take_token(0)).count();
        assert_eq!(granted, 64);
        now.store(1000, std::sync::atomic::Ordering::SeqCst);
        let granted = (0..100).filter(|_| source.take_token(1000)).count();
        assert_eq!(granted, 16, "one second refills sixteen");
    }
}
