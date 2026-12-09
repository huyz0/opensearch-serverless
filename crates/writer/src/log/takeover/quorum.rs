//! A predecessor's quorum log, read by a successor
//! (docs/specs/ebs-quorum-takeover T2, T3, D3, D6, D7): every epoch its
//! ensemble register keeps open is closed first, then each closed epoch is
//! read up to its `L`, whole entries from one replica of its fragment at
//! a time, kept within a byte bound for the take that reads them and
//! dropped when it ends (`release`).
//!
//! A replica that lacks an entry, is broken, answers another incarnation
//! or does not answer gives way to the next; one not yet sealed is sealed
//! (idempotent on a closed epoch) and read again; one answering `Trimmed`
//! past the entry proves it published. An entry no replica serves and
//! none proves published fails the read: never taken as a blob that did
//! not land. So does a malformed answer, an entry naming another slot,
//! and an epoch the register does not hold closed with entries.
//!
//! A read asks from the wanted entry to `L`, so the take's later entries
//! find them kept; once half the bound is kept, only the wanted entry is
//! asked. Each take is of one shard and releases what it kept, so N shards
//! taken over one unpublished span read it up to N times from the
//! replicas (peer calls, no S3 request): memory between takes traded for
//! re-reads. Memory: up to `MAX_KEPT` kept here plus the body
//! cache's own bound (it copies bodies out of these entries) plus one
//! read's buffer (`MAX_READ_BYTES` and one frame).
//!
//! The header cap is checked after entry `L` is read whole (at most one
//! frame), unlike the S3 log, which reads a header-sized prefix first.
//! Fencing runs under the takeover's fence lock, closing epochs over the
//! network, as the S3 log's fence writes do.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use oss_blob::StateStore;
use oss_cluster::log_ensemble::{EnsembleRead, Ensembles};
use oss_format::node_log_format::decode;
use oss_format::{EnsembleState, NodeLogEntry, NodeLogHeader, Slice};
use oss_quorum_log::{MAX_READ_BYTES, ReadRange, Refusal};

mod forget;
pub use forget::Forgot;
pub(in crate::log) use forget::Judged;

use super::entries::Entries;
use super::{Fenced, TakeoverError};
use crate::log::LogError;
use crate::log::quorum::{CloseConfig, LogPeer, close_epoch};
use crate::log::store::owned;

/// The most bytes of whole entries kept at once.
const MAX_KEPT: usize = 64 << 20;

/// Rounds of closing open epochs before a register that keeps opening
/// them is given up on, for the takeover to try again.
const MAX_ROUNDS: u32 = 8;

/// What a quorum reader asked of the replicas.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuorumReads {
    /// Read calls made.
    pub calls: u64,
    /// Bytes of entries those calls returned.
    pub bytes: u64,
    /// Epochs this reader closed.
    pub closed: u64,
}

/// One closed epoch holding entries: its last one and its replicas.
#[derive(Clone, Debug)]
struct Epoch {
    last: u64,
    replicas: Vec<(String, [u8; 16])>,
}

/// Whole entries kept, by epoch and ordinal.
#[derive(Default)]
struct Kept {
    entries: BTreeMap<(u64, u64), Arc<[u8]>>,
    bytes: usize,
}

/// Whether an epoch's opener nonce is this process's.
pub type OwnEpochs = Box<dyn Fn(&[u8; 16]) -> bool + Send + Sync>;

/// The seal timeout in force now.
pub type SealTimeout = Box<dyn Fn() -> std::time::Duration + Send + Sync>;

/// A predecessor's quorum log.
pub struct QuorumSource {
    node: String,
    state: Arc<dyn StateStore>,
    base: String,
    link: Arc<dyn LogPeer>,
    close: CloseConfig,
    /// The seal timeout read at each close, in place of `close`'s.
    timeout: Option<SealTimeout>,
    /// For this node's own log: the epochs this process opened, never
    /// closed (D4); open ones are left unread.
    own: Option<OwnEpochs>,
    /// The register as the epochs were found in it: its generation tells
    /// whether it moved, and a forget swaps on it.
    seen: Mutex<Option<EnsembleRead>>,
    epochs: Mutex<BTreeMap<u64, Epoch>>,
    kept: Mutex<Kept>,
    /// The replica that last served a read, asked first next time.
    served: Mutex<Option<String>>,
    calls: AtomicU64,
    bytes: AtomicU64,
    closed: AtomicU64,
}

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn quorum(why: impl std::fmt::Display) -> TakeoverError {
    // ALLOC: one message, when a read fails.
    TakeoverError::Quorum(why.to_string())
}

impl QuorumSource {
    /// The quorum log of `node`, its register under `base` in `state`,
    /// its replicas reached over `link`; open epochs closed with `close`.
    #[must_use]
    pub fn new(
        node: &str,
        state: Arc<dyn StateStore>,
        base: &str,
        link: Arc<dyn LogPeer>,
        close: CloseConfig,
    ) -> Self {
        Self {
            // ALLOC: one node id, once a reader.
            node: node.to_owned(),
            state,
            // ALLOC: one key prefix, once a reader.
            base: base.to_owned(),
            link,
            close,
            timeout: None,
            own: None,
            seen: Mutex::new(None),
            // ALLOC: one entry a closed epoch with entries, at most 64.
            epochs: Mutex::new(BTreeMap::new()),
            kept: Mutex::new(Kept::default()),
            served: Mutex::new(None),
            calls: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            closed: AtomicU64::new(0),
        }
    }

    /// This reader, for this node's own log: epochs `own` answers true for
    /// are this process's, never closed, and left unread while open. Only for a shard this
    /// process holds nothing unpublished of, in any epoch it wrote.
    #[must_use]
    pub fn with_own(mut self, own: OwnEpochs) -> Self {
        self.own = Some(own);
        self
    }

    /// This reader, its seal timeout read from `timeout` at each close: a
    /// reader kept for a predecessor follows a changed setting.
    #[must_use]
    pub fn with_seal_timeout(mut self, timeout: SealTimeout) -> Self {
        self.timeout = Some(timeout);
        self
    }

    fn close_config(&self) -> CloseConfig {
        self.timeout
            .as_ref()
            .map_or(self.close, |timeout| CloseConfig {
                seal_timeout: timeout(),
            })
    }

    /// Drops the whole entries kept: a take is done with them.
    pub(crate) fn release(&self) {
        *locked(&self.kept) = Kept::default();
    }

    /// The node whose log this reads.
    #[must_use]
    pub fn node(&self) -> &str {
        &self.node
    }

    /// What this reader asked of the replicas so far.
    #[must_use]
    pub fn reads(&self) -> QuorumReads {
        QuorumReads {
            calls: self.calls.load(Ordering::Relaxed),
            bytes: self.bytes.load(Ordering::Relaxed),
            closed: self.closed.load(Ordering::Relaxed),
        }
    }

    fn register(&self) -> Result<Ensembles<'_>, TakeoverError> {
        Ensembles::new(self.state.as_ref(), &self.base, &self.node).map_err(quorum)
    }

    /// Whether the register moved since the epochs were found.
    pub(super) fn moved(&self) -> Result<bool, TakeoverError> {
        let read = self.register()?.read().map_err(quorum)?;
        Ok(locked(&self.seen)
            .as_ref()
            .is_none_or(|seen| seen.generation != read.generation))
    }

    /// Closes every open epoch, then finds each closed epoch's end and
    /// last header.
    pub(super) fn fenced(&self, cap: Option<u64>) -> Result<Fenced, TakeoverError> {
        let read = self.close_open()?;
        // ALLOC: one entry an epoch the register keeps, at most 64.
        let mut epochs = BTreeMap::new();
        for e in &read.ensemble.epochs {
            let EnsembleState::Closed(Some(last)) = e.state else {
                continue;
            };
            let [fragment] = e.fragments.as_slice() else {
                return Err(quorum(format_args!(
                    "epoch {} names {} fragments",
                    e.epoch,
                    e.fragments.len()
                )));
            };
            let replicas = fragment
                .replicas
                .iter()
                .map(|r| (r.node_id.clone(), r.incarnation))
                // ALLOC: one name a replica, at most three.
                .collect();
            epochs.insert(e.epoch, Epoch { last, replicas });
        }
        // Added to, never replaced: a closed epoch's `L` never changes, and
        // readers holding an earlier fence may still ask for its entries.
        locked(&self.epochs).extend(epochs.iter().map(|(e, i)| (*e, i.clone())));
        // ALLOC: one entry an epoch the register keeps, at most 64.
        let mut ends = BTreeMap::new();
        // ALLOC: as above.
        let mut last_headers = BTreeMap::new();
        for e in &read.ensemble.epochs {
            let Some(epoch) = epochs.get(&e.epoch) else {
                ends.insert(e.epoch, 0);
                last_headers.insert(e.epoch, None);
                continue;
            };
            ends.insert(e.epoch, epoch.last.saturating_add(1));
            let header = match self.read_entry(e.epoch, epoch.last)? {
                Some(NodeLogEntry::Records(header)) => Some(header),
                None => None,
                Some(NodeLogEntry::Fence(_)) => {
                    return Err(quorum(format_args!(
                        "epoch {} holds a fence at its last entry",
                        e.epoch
                    )));
                }
            };
            if let (Some(cap), Some(h)) = (cap, &header)
                && h.body_offset > cap
            {
                return Err(LogError::HeaderTooLarge {
                    bytes: h.body_offset,
                    cap,
                }
                .into());
            }
            last_headers.insert(e.epoch, header.map(Arc::new));
        }
        *locked(&self.seen) = Some(read);
        Ok(Fenced { ends, last_headers })
    }

    /// Closes every epoch the register shows open, oldest first, until a
    /// read finds none open: the register as it then stands. A round is
    /// spent only when a read shows an epoch open above any seen open
    /// before, so a crash-looped predecessor's many open epochs close in
    /// one round.
    fn close_open(&self) -> Result<EnsembleRead, TakeoverError> {
        let register = self.register()?;
        let mut rounds = 0;
        let mut highest_seen = None;
        loop {
            let read = register.read().map_err(quorum)?;
            let open: Vec<u64> = read
                .ensemble
                .epochs
                .iter()
                .filter(|e| e.state == EnsembleState::Open)
                .filter(|e| !self.own.as_ref().is_some_and(|own| own(&e.opener)))
                .map(|e| e.epoch)
                // ALLOC: one number an open epoch, at most 64.
                .collect();
            let Some(&top) = open.iter().max() else {
                return Ok(read);
            };
            if highest_seen.is_none_or(|h| top > h) {
                if rounds == MAX_ROUNDS {
                    return Err(quorum(format_args!(
                        "the register kept opening epochs for {MAX_ROUNDS} rounds"
                    )));
                }
                rounds = rounds.saturating_add(1);
                highest_seen = Some(top);
            }
            for epoch in open {
                close_epoch(
                    &register,
                    &self.link,
                    &self.node,
                    epoch,
                    self.close_config(),
                )
                .map_err(quorum)?;
                self.closed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The whole entry at `ordinal` of `epoch`: kept, or read from the
    /// first replica that serves it, with the entries after it in the same
    /// answer kept too. `None` for an entry past the epoch's end or that a
    /// replica proves published.
    fn entry(&self, epoch: u64, ordinal: u64) -> Result<Option<Arc<[u8]>>, TakeoverError> {
        if let Some(kept) = locked(&self.kept).entries.get(&(epoch, ordinal)) {
            return Ok(Some(Arc::clone(kept)));
        }
        let Some(info) = locked(&self.epochs).get(&epoch).cloned() else {
            return Err(quorum(format_args!(
                "epoch {epoch} is not a closed epoch of the register with entries"
            )));
        };
        if ordinal > info.last {
            return Ok(None);
        }
        let near_full = locked(&self.kept).bytes >= MAX_KEPT / 2;
        let range = ReadRange {
            writer: &self.node,
            epoch,
            from: ordinal,
            to: if near_full { ordinal } else { info.last },
            max_bytes: MAX_READ_BYTES,
        };
        // ALLOC: one read's entries, at most MAX_READ_BYTES past the first
        // (a frame is at most MAX_FRAME), dropped after the read.
        let mut buf = Vec::new();
        let mut why = None;
        let mut replicas = info.replicas;
        if let Some(served) = locked(&self.served).as_deref()
            && let Some(at) = replicas.iter().position(|(n, _)| n == served)
        {
            replicas.swap(0, at);
        }
        for (node, incarnation) in &replicas {
            for attempt in 0..2 {
                self.calls.fetch_add(1, Ordering::Relaxed);
                match self.link.read(node, &range, Some(*incarnation), &mut buf) {
                    Ok(Ok(answer)) => {
                        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
                        self.bytes.fetch_add(len, Ordering::Relaxed);
                        if answer.entries.first().is_some_and(|(o, _)| *o == ordinal) {
                            if locked(&self.served).as_deref() != Some(node) {
                                // ALLOC: one node id, when the serving replica changes.
                                *locked(&self.served) = Some(node.clone());
                            }
                            if let Some(entry) = self.keep(epoch, &answer.entries, &buf) {
                                return Ok(Some(entry));
                            }
                            // ALLOC: one message a failed replica, at most three a read.
                            why = Some(format!("{node} answered a range outside its bytes"));
                        } else {
                            // ALLOC: as above.
                            why = Some(format!("{node} lacks it"));
                        }
                    }
                    Ok(Err(Refusal::NotSealed)) if attempt == 0 => {
                        // Sealing a closed epoch again changes nothing.
                        let _ = self.link.seal(node, &self.node, epoch);
                        continue;
                    }
                    // Below a trim point the writer sent: published.
                    Ok(Err(Refusal::Trimmed { trim })) if ordinal < trim => return Ok(None),
                    // ALLOC: as above.
                    Ok(Err(refusal)) => why = Some(format!("{node} refused: {refusal:?}")),
                    // ALLOC: as above.
                    Err(e) => why = Some(format!("{node}: {e}")),
                }
                break;
            }
        }
        // Forgotten since the fence: it held nothing unpublished.
        if self.forgotten(epoch)? {
            return Ok(None);
        }
        Err(quorum(format_args!(
            "no replica served entry {ordinal} of epoch {epoch} ({})",
            why.unwrap_or_default()
        )))
    }

    /// Keeps the entries one answer read, one by one from the first, and
    /// answers the first; `None` when the first lies outside `buf`.
    fn keep(
        &self,
        epoch: u64,
        entries: &[(u64, std::ops::Range<usize>)],
        buf: &[u8],
    ) -> Option<Arc<[u8]>> {
        let mut kept = locked(&self.kept);
        let mut first = None;
        let (mut want, first_range) = entries.first().map(|(o, r)| (*o, r))?;
        buf.get(first_range.clone())?;
        for (ordinal, range) in entries {
            if *ordinal != want {
                break;
            }
            want = want.saturating_add(1);
            let Some(bytes) = buf.get(range.clone()) else {
                break;
            };
            // ALLOC: one entry's bytes, within MAX_KEPT (or one entry past it, not kept).
            let entry: Arc<[u8]> = Arc::from(bytes);
            if kept.bytes.saturating_add(entry.len()) > MAX_KEPT {
                // Past the bound: what is kept goes, oldest takes first.
                *kept = Kept::default();
            }
            if entry.len() <= MAX_KEPT {
                kept.bytes = kept.bytes.saturating_add(entry.len());
                kept.entries.insert((epoch, *ordinal), Arc::clone(&entry));
            }
            first.get_or_insert(entry);
        }
        first
    }

    fn bytes_of(
        &self,
        epoch: u64,
        header: &NodeLogHeader<'_>,
        offset: u64,
        length: u64,
    ) -> Result<Vec<u8>, TakeoverError> {
        let entry = self.entry(epoch, header.ordinal)?.ok_or_else(|| {
            quorum(format_args!(
                "entry {} of epoch {epoch} is gone",
                header.ordinal
            ))
        })?;
        let start = header
            .body_offset
            .checked_add(offset)
            .and_then(|s| usize::try_from(s).ok());
        let end = start.and_then(|s| usize::try_from(length).ok().and_then(|l| s.checked_add(l)));
        let bytes = start
            .zip(end)
            .and_then(|(s, e)| entry.get(s..e))
            .ok_or(LogError::OutOfRange("slice"))?;
        // ALLOC: one body or slice, at most one entry's bytes (MAX_FRAME).
        Ok(bytes.to_vec())
    }
}

impl Entries for QuorumSource {
    fn read_entry(
        &self,
        epoch: u64,
        ordinal: u64,
    ) -> Result<Option<NodeLogEntry<'static>>, TakeoverError> {
        let Some(bytes) = self.entry(epoch, ordinal)? else {
            return Ok(None);
        };
        let entry = owned(decode(&bytes).map_err(LogError::Format)?);
        if let NodeLogEntry::Records(h) = &entry
            && h.ordinal != ordinal
        {
            return Err(quorum(format_args!(
                "entry {ordinal} of epoch {epoch} names slot {}",
                h.ordinal
            )));
        }
        Ok(Some(entry))
    }

    fn read_body(&self, epoch: u64, header: &NodeLogHeader<'_>) -> Result<Vec<u8>, TakeoverError> {
        self.bytes_of(epoch, header, 0, header.body_length())
    }

    fn read_slice(
        &self,
        epoch: u64,
        header: &NodeLogHeader<'_>,
        slice: &Slice,
    ) -> Result<Vec<u8>, TakeoverError> {
        if !header.slices.contains(slice) {
            return Err(LogError::OutOfRange("slice").into());
        }
        self.bytes_of(epoch, header, slice.offset, slice.length.into())
    }
}
