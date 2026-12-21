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
//! A take's read asks from the wanted entry to the end of the run of its
//! shard it reads (`choice`), so its later entries find them kept and
//! other shards' entries are not read; replicas are asked fastest first.
//! Each take is of one shard and releases what it kept. Past `MAX_KEPT`
//! what is kept is dropped and reading goes on. Memory: up to `MAX_KEPT`
//! kept here plus the body
//! cache's own bound (it copies bodies out of these entries) plus one
//! read's buffer (`MAX_READ_BYTES` and one frame).
//!
//! A quorum entry carries no running index, so at fence the reader also
//! reads every entry's header from `L`'s trim point to `L` and derives each
//! shard's runs from their slices (`scan`), keeping none of them; what a
//! take kept is released when the fence ends too, so a reader kept
//! between takes keeps no entries.
//!
//! The fence reads headers only: each replica answers an entry's prefix
//! and header, read whole from its disk and checked there, so a fence
//! reads about the span's header bytes. The header cap counts every
//! header the scan reads, `L`'s included.
//! Fencing runs under the takeover's fence lock, closing epochs over the
//! network, as the S3 log's fence writes do.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use oss_blob::StateStore;
use oss_cluster::log_ensemble::{EnsembleRead, Ensembles};
use oss_format::{EnsembleState, OrdinalRange};
use oss_quorum_log::{MAX_READ_BYTES, ReadRange, Refusal};

mod choice;
mod forget;
mod own_copy;
pub use own_copy::OwnCopy;
mod scan;
pub use forget::Forgot;
pub(in crate::log) use forget::Judged;

use super::{Fenced, TakeoverError};
use crate::log::LogError;
use crate::log::quorum::{CloseConfig, LogPeer};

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
    /// Bytes of whole entries kept now.
    pub kept: u64,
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

/// What a replica answered for one entry.
enum Found {
    /// The whole entry.
    Entry(Arc<[u8]>),
    /// For a headers read: consecutive entries from the one asked, each
    /// its prefix and header only (never kept).
    Headers(Vec<(u64, Arc<[u8]>)>),
    /// Every entry of the epoch below `below` is published (proven by a
    /// replica's trim point, or by the epoch being forgotten), or the
    /// entry is past the epoch's end.
    Published { below: u64 },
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
    /// For this node's own log: its own replica's incarnation, whose proof
    /// alone closes a previous process's epoch no seal quorum answers.
    own_copy: Option<OwnCopy>,
    /// The register as the epochs were found in it: its generation tells
    /// whether it moved, and a forget swaps on it.
    seen: Mutex<Option<EnsembleRead>>,
    epochs: Mutex<BTreeMap<u64, Epoch>>,
    kept: Mutex<Kept>,
    /// Replica order and read sizes.
    choice: choice::Choice,
    calls: AtomicU64,
    bytes: AtomicU64,
    closed: AtomicU64,
    /// The most runs a derived index may hold.
    max_runs: usize,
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
            own_copy: None,
            seen: Mutex::new(None),
            // ALLOC: one entry a closed epoch with entries, at most 64.
            epochs: Mutex::new(BTreeMap::new()),
            kept: Mutex::new(Kept::default()),
            choice: choice::Choice::default(),
            calls: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            closed: AtomicU64::new(0),
            max_runs: scan::MAX_RUNS,
        }
    }

    /// This reader, its fence failing once an epoch's derived index would
    /// hold more than `max_runs` runs (default about a million).
    #[must_use]
    pub fn with_max_runs(mut self, max_runs: usize) -> Self {
        self.max_runs = max_runs;
        self
    }

    /// This reader, for this node's own log: epochs `own` answers true for
    /// are this process's, never closed, and left unread while open. A
    /// shard of this process is read only once every epoch holding its
    /// unpublished entries is closed (docs/specs/ebs-own-reopen).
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

    /// Notes that a take reads `run` of `epoch` next: whole-entry reads
    /// inside it ask up to its end.
    pub(super) fn reading(&self, epoch: u64, run: OrdinalRange) {
        self.choice.reading(epoch, run);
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
            kept: u64::try_from(locked(&self.kept).bytes).unwrap_or(u64::MAX),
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
    /// last header, with the index derived from the entries up to it.
    /// Keeps no entries after, whatever the outcome.
    pub(super) fn fenced(&self, cap: Option<u64>) -> Result<Fenced, TakeoverError> {
        let fenced = self.fence(cap);
        self.release();
        fenced
    }

    fn fence(&self, cap: Option<u64>) -> Result<Fenced, TakeoverError> {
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
        let mut scanned = 0;
        for e in &read.ensemble.epochs {
            let Some(epoch) = epochs.get(&e.epoch) else {
                ends.insert(e.epoch, 0);
                last_headers.insert(e.epoch, None);
                continue;
            };
            ends.insert(e.epoch, epoch.last.saturating_add(1));
            let header = match self.leading(e.epoch, epoch.last)? {
                Some(bytes) => Some(scan::decoded(e.epoch, epoch.last, &bytes)?),
                None => None,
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
            let header = match header {
                Some(mut h) => {
                    scanned = scanned.max(scan::derive(self, e.epoch, &mut h, cap)?);
                    Some(Arc::new(h))
                }
                None => None,
            };
            last_headers.insert(e.epoch, header);
        }
        *locked(&self.seen) = Some(read);
        Ok(Fenced {
            ends,
            last_headers,
            scanned,
        })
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
                self.close_one(&register, epoch).map_err(quorum)?;
                self.closed.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    /// The prefix and header of the entry at `ordinal` of `epoch` (or the
    /// whole entry, when kept), as `found`; `None` as for `entry`.
    fn leading(&self, epoch: u64, ordinal: u64) -> Result<Option<Arc<[u8]>>, TakeoverError> {
        Ok(match self.found(epoch, ordinal, true)? {
            Found::Entry(entry) => Some(entry),
            Found::Headers(run) => run.into_iter().next().map(|(_, bytes)| bytes),
            Found::Published { .. } => None,
        })
    }

    /// The whole entry at `ordinal` of `epoch`, as `found`; `None` for an
    /// entry past the epoch's end or that a replica proves published.
    fn entry(&self, epoch: u64, ordinal: u64) -> Result<Option<Arc<[u8]>>, TakeoverError> {
        match self.found(epoch, ordinal, false)? {
            Found::Entry(entry) => Ok(Some(entry)),
            Found::Published { .. } => Ok(None),
            Found::Headers(_) => Err(quorum("a whole-entry read answered headers")),
        }
    }

    /// The whole entry at `ordinal` of `epoch`: kept, or read from the
    /// first replica that serves it, with the entries after it in the same
    /// answer kept too. With `headers`, the leading bytes of the entries
    /// from it instead, read from a replica (a kept entry serves too).
    fn found(&self, epoch: u64, ordinal: u64, headers: bool) -> Result<Found, TakeoverError> {
        if let Some(kept) = locked(&self.kept).entries.get(&(epoch, ordinal)) {
            return Ok(Found::Entry(Arc::clone(kept)));
        }
        let Some(info) = locked(&self.epochs).get(&epoch).cloned() else {
            return Err(quorum(format_args!(
                "epoch {epoch} is not a closed epoch of the register with entries"
            )));
        };
        if ordinal > info.last {
            return Ok(Found::Published { below: u64::MAX });
        }
        let range = ReadRange {
            writer: &self.node,
            epoch,
            from: ordinal,
            to: if headers {
                info.last
            } else {
                self.choice.read_to(epoch, ordinal, info.last)
            },
            max_bytes: MAX_READ_BYTES,
            headers,
        };
        // ALLOC: one read's entries, at most MAX_READ_BYTES past the first
        // (a frame is at most MAX_FRAME), dropped after the read.
        let mut buf = Vec::new();
        let mut why = None;
        let mut replicas = info.replicas;
        self.choice.order(&mut replicas);
        for (node, incarnation) in &replicas {
            for attempt in 0..2 {
                self.calls.fetch_add(1, Ordering::Relaxed);
                let began = Instant::now();
                let read = self.link.read(node, &range, Some(*incarnation), &mut buf);
                let took = began.elapsed();
                match read {
                    Ok(Ok(answer)) => {
                        let len = u64::try_from(buf.len()).unwrap_or(u64::MAX);
                        self.bytes.fetch_add(len, Ordering::Relaxed);
                        if answer.entries.first().is_some_and(|(o, _)| *o == ordinal) {
                            if headers {
                                if let Some(run) = scan::run_of(&answer.entries, &buf) {
                                    self.choice.record(node, took);
                                    return Ok(Found::Headers(run));
                                }
                            } else if let Some(entry) = self.keep(epoch, &answer.entries, &buf) {
                                self.choice.record(node, took);
                                return Ok(Found::Entry(entry));
                            }
                            // ALLOC: one message a failed replica, at most three a read.
                            why = Some(format!("{node} answered a range outside its bytes"));
                        } else {
                            // ALLOC: as above.
                            why = Some(format!("{node} lacks it"));
                            // Lacking an entry (it missed the write's ack
                            // quorum) says nothing of its speed.
                            break;
                        }
                    }
                    Ok(Err(Refusal::NotSealed)) if attempt == 0 => {
                        // Sealing a closed epoch again changes nothing.
                        let _ = self.link.seal(node, &self.node, epoch);
                        continue;
                    }
                    // Below a trim point the writer sent: published.
                    Ok(Err(Refusal::Trimmed { trim })) if ordinal < trim => {
                        self.choice.record(node, took);
                        return Ok(Found::Published { below: trim });
                    }
                    // ALLOC: as above.
                    Ok(Err(refusal)) => why = Some(format!("{node} refused: {refusal:?}")),
                    // ALLOC: as above.
                    Err(e) => why = Some(format!("{node}: {e}")),
                }
                self.choice.failed(node);
                break;
            }
        }
        // Forgotten since the fence: it held nothing unpublished.
        if self.forgotten(epoch)? {
            return Ok(Found::Published { below: u64::MAX });
        }
        Err(quorum(format_args!(
            "no replica served entry {ordinal} of epoch {epoch} ({})",
            why.unwrap_or_default()
        )))
    }
}
