//! The ensemble register of a node's quorum write log
//! (docs/specs/ebs-quorum-writer W4, ADR 0901 Q3), over the `StateStore`
//! plug: one register a node, written by compare-and-swap.
//!
//! Every write here is one attempt. A conflict is answered with the value
//! read after it, never retried over it: the caller decides afresh. An
//! `Err` from the store, or a conflict that names no generation (a store
//! retry after a lost answer), is ambiguous, so it is followed by a read
//! that decides whether the write landed by the attempt's own mark (an
//! open's nonce, a close's opener and state). A write not seen there can
//! still land only while the register is where the attempt read it.
//!
//! The register is never deleted: a re-created one would start its floor
//! again and reuse epoch numbers. Callers also never reuse a nonce.

use std::fmt;

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobError, StateStore, SwapOutcome};
use oss_format::{
    EnsembleEpoch, EnsembleFragment, EnsembleState, FormatError, LogEnsemble, MAX_ENSEMBLE_BYTES,
    MAX_ENSEMBLE_EPOCHS, MAX_ENSEMBLE_NUMBER, check_log_ensemble, decode_log_ensemble,
    encode_log_ensemble, log_ensemble_key,
};

/// The register's value and the generation it was read at
/// ([`ABSENT_GENERATION`] and an empty value when there is none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EnsembleRead {
    /// The generation, for the next swap.
    pub generation: u64,
    /// The value.
    pub ensemble: LogEnsemble,
}

impl EnsembleRead {
    /// The epoch `epoch`, if the register keeps it.
    pub fn epoch(&self, epoch: u64) -> Option<&EnsembleEpoch> {
        self.ensemble.epochs.iter().find(|e| e.epoch == epoch)
    }

    /// The epoch opened by the attempt `opener`, if it landed.
    pub fn opened_by(&self, opener: &[u8; 16]) -> Option<&EnsembleEpoch> {
        self.ensemble.epochs.iter().find(|e| &e.opener == opener)
    }
}

/// Why a register operation did not do what was asked.
#[derive(Debug)]
pub enum EnsembleError {
    /// The register moved since the read the operation started from: the
    /// value now, read after the conflict.
    Conflict(EnsembleRead),
    /// The store failed and the read after it does not show the write: it
    /// may land later. The value then.
    NotSeen(EnsembleRead),
    /// The register keeps [`MAX_ENSEMBLE_EPOCHS`] epochs, none closed
    /// empty, or its value would pass [`MAX_ENSEMBLE_BYTES`]: nothing was
    /// written.
    Full,
    /// The floor is at [`MAX_ENSEMBLE_NUMBER`]: no epoch can be opened.
    Exhausted,
    /// The epoch to close is not kept with that opener, or is closed at
    /// another entry.
    NoSuchEpoch,
    /// The nonce already opened an epoch in the register: one nonce an
    /// attempt.
    ReusedNonce,
    /// The store failed, and so did the read after it, or a read failed.
    Store(BlobError),
    /// The stored value or the one to write breaks the format.
    Corrupt(FormatError),
}

impl fmt::Display for EnsembleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Conflict(_) => f.write_str("the log ensemble register moved"),
            Self::NotSeen(_) => f.write_str("a log ensemble write's outcome is unknown"),
            Self::Full => f.write_str("the log ensemble register is full"),
            Self::Exhausted => f.write_str("the log ensemble's epochs are exhausted"),
            Self::NoSuchEpoch => f.write_str("no such open epoch in the log ensemble"),
            Self::ReusedNonce => f.write_str("a log ensemble nonce was used twice"),
            Self::Store(e) => write!(f, "log ensemble register: {e}"),
            Self::Corrupt(e) => write!(f, "log ensemble register: {e}"),
        }
    }
}

impl std::error::Error for EnsembleError {}

/// The result of a register operation.
pub type EnsembleResult<T> = Result<T, EnsembleError>;

/// One node's ensemble register.
pub struct Ensembles<'s> {
    state: &'s dyn StateStore,
    key: String,
}

impl<'s> Ensembles<'s> {
    /// The register of `node` under `base`.
    ///
    /// # Errors
    ///
    /// [`EnsembleError::Corrupt`] for a bad base or node id.
    pub fn new(state: &'s dyn StateStore, base: &str, node: &str) -> EnsembleResult<Self> {
        let key = log_ensemble_key(base, node).map_err(EnsembleError::Corrupt)?;
        Ok(Self { state, key })
    }

    /// Reads the register.
    ///
    /// # Errors
    ///
    /// The store's error, or [`EnsembleError::Corrupt`].
    pub fn read(&self) -> EnsembleResult<EnsembleRead> {
        // ALLOC: one read buffer, the register's bound.
        let mut buf = vec![0u8; MAX_ENSEMBLE_BYTES.min(self.state.max_value())];
        match self.state.read(&self.key, &mut buf) {
            Ok(None) => Ok(EnsembleRead {
                generation: ABSENT_GENERATION,
                ensemble: LogEnsemble::default(),
            }),
            Ok(Some(read)) => {
                let bytes = buf.get(..read.len).unwrap_or(&[]);
                let ensemble = decode_log_ensemble(bytes).map_err(EnsembleError::Corrupt)?;
                Ok(EnsembleRead {
                    generation: read.generation,
                    ensemble,
                })
            }
            // A value past the buffer: written past this bound, never by it.
            Err(BlobError::InvalidArgument(_)) => {
                Err(EnsembleError::Corrupt(FormatError::Corrupt {
                    what: "log ensemble",
                    reason: "the stored value is past its bound",
                }))
            }
            Err(e) => Err(EnsembleError::Store(e)),
        }
    }

    /// Opens the epoch `floor + 1` of `from`, raising the floor to it, with
    /// the attempt's `opener` nonce and its first `fragment`, in one write
    /// that also drops the epochs closed empty when `from` keeps
    /// [`MAX_ENSEMBLE_EPOCHS`]:
    /// a create when the register is absent, else a swap on `from`'s
    /// generation. Answers the value written. It does not check what epochs
    /// `from` holds open: refusing over a previous process's epoch is the
    /// caller's rule.
    ///
    /// # Errors
    ///
    /// [`EnsembleError::Conflict`] when the register moved,
    /// [`EnsembleError::NotSeen`] when the store failed and the read after
    /// it does not show `opener`, [`EnsembleError::Full`],
    /// [`EnsembleError::Exhausted`], [`EnsembleError::ReusedNonce`],
    /// [`EnsembleError::Corrupt`] for a value that breaks the format, or the
    /// store's error when the read after a failure fails too.
    pub fn open(
        &self,
        from: &EnsembleRead,
        opener: [u8; 16],
        fragment: EnsembleFragment,
    ) -> EnsembleResult<EnsembleRead> {
        self.open_forgetting(from, opener, fragment, &[])
    }

    /// [`Ensembles::open`], dropping in the same write each epoch of
    /// `forget` (number and opener) that `from` keeps closed with that
    /// opener (docs/specs/ebs-quorum-upkeep U1). The opened epoch is the
    /// highest, so every closed epoch may go.
    ///
    /// # Errors
    ///
    /// As [`Ensembles::open`].
    pub fn open_forgetting(
        &self,
        from: &EnsembleRead,
        opener: [u8; 16],
        fragment: EnsembleFragment,
        forget: &[(u64, [u8; 16])],
    ) -> EnsembleResult<EnsembleRead> {
        if from.ensemble.floor >= MAX_ENSEMBLE_NUMBER {
            return Err(EnsembleError::Exhausted);
        }
        if from.opened_by(&opener).is_some() {
            return Err(EnsembleError::ReusedNonce);
        }
        let epoch = from.ensemble.floor.saturating_add(1);
        let mut next = from.ensemble.clone();
        next.epochs.retain(|e| !forgettable(e, forget));
        if next.epochs.len() >= MAX_ENSEMBLE_EPOCHS {
            // At the epoch bound, epochs closed empty go first: they hold
            // nothing to read, and the floor keeps their numbers unused.
            next.epochs
                .retain(|e| e.state != EnsembleState::Closed(None));
            if next.epochs.len() >= MAX_ENSEMBLE_EPOCHS {
                return Err(EnsembleError::Full);
            }
        }
        next.floor = epoch;
        next.epochs.push(EnsembleEpoch {
            epoch,
            opener,
            state: EnsembleState::Open,
            // ALLOC: the epoch's first fragment.
            fragments: vec![fragment],
        });
        self.write(from, next, |read| read.opened_by(&opener).is_some())
    }

    /// Closes the open `epoch` of `from`, opened by `opener`, at `last`
    /// (`None` for an epoch holding no entry). Closing an epoch already
    /// closed at `last` answers `from` unchanged, with no write.
    ///
    /// # Errors
    ///
    /// [`EnsembleError::NoSuchEpoch`] when `from` does not keep `epoch`
    /// with `opener` open (or closed at `last`), and as [`Ensembles::open`].
    pub fn close(
        &self,
        from: &EnsembleRead,
        epoch: u64,
        opener: &[u8; 16],
        last: Option<u64>,
    ) -> EnsembleResult<EnsembleRead> {
        let closed = EnsembleState::Closed(last);
        let mine = |read: &EnsembleRead| {
            read.epoch(epoch)
                .filter(|e| &e.opener == opener)
                .map(|e| e.state)
        };
        match mine(from) {
            Some(EnsembleState::Open) => {}
            Some(state) if state == closed => return Ok(from.clone()),
            _ => return Err(EnsembleError::NoSuchEpoch),
        }
        let mut next = from.ensemble.clone();
        for e in &mut next.epochs {
            if e.epoch == epoch {
                e.state = closed;
            }
        }
        self.write(from, next, |read| mine(read) == Some(closed))
    }

    /// Drops each epoch of `forget` (number and opener) that `from` keeps
    /// closed with that opener, except the register's highest epoch,
    /// which deposing a zombie process reads (docs/specs/ebs-quorum-upkeep
    /// U1). Answers `from` unchanged, with no write, when none goes.
    ///
    /// # Errors
    ///
    /// [`EnsembleError::Conflict`] when the register moved,
    /// [`EnsembleError::NotSeen`] when the store failed and the read after
    /// it still shows one of them, [`EnsembleError::Corrupt`], or the
    /// store's error when the read after a failure fails too.
    pub fn forget(
        &self,
        from: &EnsembleRead,
        forget: &[(u64, [u8; 16])],
    ) -> EnsembleResult<EnsembleRead> {
        let highest = from.ensemble.epochs.iter().map(|e| e.epoch).max();
        let gone = |e: &EnsembleEpoch| forgettable(e, forget) && Some(e.epoch) != highest;
        if !from.ensemble.epochs.iter().any(gone) {
            return Ok(from.clone());
        }
        let mut next = from.ensemble.clone();
        next.epochs.retain(|e| !gone(e));
        self.write(from, next, |read| !read.ensemble.epochs.iter().any(gone))
    }

    /// Writes `next` over `from` once; after an ambiguous failure, `landed`
    /// decides from a fresh read.
    fn write(
        &self,
        from: &EnsembleRead,
        next: LogEnsemble,
        landed: impl Fn(&EnsembleRead) -> bool,
    ) -> EnsembleResult<EnsembleRead> {
        check_log_ensemble(&next).map_err(EnsembleError::Corrupt)?;
        // Every other rule holds, so a refusal now is the byte bound.
        let value = match encode_log_ensemble(&next) {
            Ok(value) if value.len() <= self.state.max_value() => value,
            _ => return Err(EnsembleError::Full),
        };
        let written = if from.generation == ABSENT_GENERATION {
            self.state.create(&self.key, value.as_bytes())
        } else {
            self.state
                .swap(&self.key, from.generation, value.as_bytes())
        };
        match written {
            Ok(SwapOutcome::Applied(generation)) => Ok(EnsembleRead {
                generation,
                ensemble: next,
            }),
            Ok(SwapOutcome::Conflict(Some(_))) => Err(EnsembleError::Conflict(self.read()?)),
            Ok(SwapOutcome::Conflict(None)) => {
                let now = self.read()?;
                self.decide(from, now, &landed)
            }
            Err(e) => {
                let now = self.read().map_err(|_| EnsembleError::Store(e))?;
                self.decide(from, now, &landed)
            }
        }
    }

    /// After an ambiguous answer: landed if `now` shows the write; else it
    /// can still land only while the register is at `from`'s generation.
    fn decide(
        &self,
        from: &EnsembleRead,
        now: EnsembleRead,
        landed: &impl Fn(&EnsembleRead) -> bool,
    ) -> EnsembleResult<EnsembleRead> {
        if landed(&now) {
            Ok(now)
        } else if now.generation == from.generation {
            Err(EnsembleError::NotSeen(now))
        } else {
            Err(EnsembleError::Conflict(now))
        }
    }
}

/// Whether `epoch` is one of `forget` (number and opener), closed.
fn forgettable(epoch: &EnsembleEpoch, forget: &[(u64, [u8; 16])]) -> bool {
    matches!(epoch.state, EnsembleState::Closed(_))
        && forget
            .iter()
            .any(|(n, opener)| *n == epoch.epoch && *opener == epoch.opener)
}
