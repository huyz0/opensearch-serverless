//! A peer store that tells who failed a copy and gives up on a slow peer:
//! the copier's GET through it is cut once the peer has taken longer than
//! a first-byte allowance plus the extent at a floor rate, not counting
//! the time the copier spends writing and pacing what arrived.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use oss_blob::{
    BlobError, BlobResult, BlobStore, ByteRange, ChunkSink, ChunkSource, CreateOutcome, GetOutcome,
    ListPage, Meter, ObjectMeta, RegisterRead, SwapOutcome,
};

/// What a peer has to answer one extent's first byte in.
pub const FIRST_BYTE: Duration = Duration::from_millis(300);

/// The slowest a peer may send an extent, in bytes a second: slower, S3
/// copies it instead.
pub const MIN_PEER_RATE: u64 = 16 << 20;

/// Who failed the last copy through a [`Watched`] store.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Blame {
    /// The copy never reached the peer (held already, no room, a local
    /// error before the GET).
    #[default]
    Untouched,
    /// The peer answered, all of it in time.
    Answered,
    /// The peer failed or refused.
    Peer,
    /// Writing what the peer sent failed here.
    Local,
    /// The peer took longer than its allowance: cut.
    Slow,
}

#[derive(Default)]
struct Armed {
    budget: Duration,
    blame: Blame,
}

/// `inner` with the copier's GETs watched.
pub(super) struct Watched {
    inner: Arc<dyn BlobStore>,
    armed: Mutex<Armed>,
}

/// The longest a peer may take for `len` bytes.
pub(super) fn allowance(len: u64) -> Duration {
    let millis = len.saturating_mul(1_000) / MIN_PEER_RATE;
    FIRST_BYTE.saturating_add(Duration::from_millis(millis))
}

impl Watched {
    pub(super) fn new(inner: Arc<dyn BlobStore>) -> Self {
        Self {
            inner,
            armed: Mutex::new(Armed::default()),
        }
    }

    fn armed(&self) -> std::sync::MutexGuard<'_, Armed> {
        self.armed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Readies a copy of `len` bytes.
    pub(super) fn arm(&self, len: u64) {
        *self.armed() = Armed {
            budget: allowance(len),
            blame: Blame::Untouched,
        };
    }

    /// Who failed the copy since the last [`Watched::arm`].
    pub(super) fn blame(&self) -> Blame {
        self.armed().blame
    }
}

const READ_ONLY: BlobError = BlobError::Denied;

impl BlobStore for Watched {
    fn meter(&self) -> &Meter {
        self.inner.meter()
    }

    fn get(
        &self,
        key: &str,
        range: ByteRange,
        buf: &mut [u8],
        sink: &mut dyn ChunkSink,
    ) -> BlobResult<GetOutcome> {
        let budget = self.armed().budget;
        let started = Instant::now();
        let mut writing = Duration::ZERO;
        let (mut local, mut slow) = (false, false);
        let got = self.inner.get(key, range, buf, &mut |chunk: &[u8]| {
            let at = Instant::now();
            if at.duration_since(started).saturating_sub(writing) > budget {
                slow = true;
                return Err(BlobError::Unavailable);
            }
            let accepted = sink.accept(chunk);
            writing = writing.saturating_add(at.elapsed());
            local = accepted.is_err();
            accepted
        });
        let late = started.elapsed().saturating_sub(writing) > budget;
        self.armed().blame = match &got {
            _ if slow => Blame::Slow,
            Err(_) if local => Blame::Local,
            Err(_) => Blame::Peer,
            // Arrived whole, but slower than the floor: kept, and the peer
            // is left alone for a while.
            Ok(_) if late => Blame::Slow,
            Ok(_) => Blame::Answered,
        };
        got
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
        self.inner.head(key)
    }

    fn delete(&self, _key: &str) -> BlobResult<()> {
        Err(READ_ONLY)
    }

    // LIST: refused, not issued.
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
