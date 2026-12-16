//! What a change remembers of the bytes it wrote: a marker swap whose
//! answer was lost may have applied, so bytes a change wrote are deleted
//! only when a marker read since does not name them, or when no swap that
//! named them may have applied.

use oss_blob::SwapOutcome;

use crate::error::MetaError;

/// How a marker swap ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Swapped {
    /// It applied.
    Applied,
    /// It did not apply: the store saw another generation.
    Refused,
    /// The store refused without saying what it held: after a lost answer,
    /// the swap may have applied and been replaced since.
    Unknown,
}

impl From<SwapOutcome> for Swapped {
    fn from(outcome: SwapOutcome) -> Self {
        match outcome {
            SwapOutcome::Applied(_) => Self::Applied,
            SwapOutcome::Conflict(Some(_)) => Self::Refused,
            SwapOutcome::Conflict(None) => Self::Unknown,
        }
    }
}

/// The bytes a put or update wrote and has not seen named yet.
#[derive(Debug, Default)]
pub(crate) struct Unnamed {
    id: Option<String>,
    maybe_named: bool,
}

impl Unnamed {
    /// The bytes' content id, if any were written.
    pub(crate) fn id(&self) -> Option<&str> {
        self.id.as_deref()
    }

    /// Remembers newly written bytes.
    pub(crate) fn set(&mut self, id: String) {
        self.id = Some(id);
        self.maybe_named = false;
    }

    /// Records a swap that named the bytes.
    pub(crate) fn sent(&mut self, swapped: &Result<Swapped, MetaError>) {
        if !matches!(swapped, Ok(Swapped::Applied | Swapped::Refused)) {
            self.maybe_named = true;
        }
    }

    /// Forgets the bytes and hands back their id to delete, unless `named`
    /// says a marker read after every swap names them (then they are live).
    pub(crate) fn take_unless(&mut self, named: impl Fn(&str) -> bool) -> Option<String> {
        let id = self.id.take()?;
        self.maybe_named = false;
        (!named(&id)).then_some(id)
    }

    /// Forgets the bytes and hands back their id.
    pub(crate) fn take(&mut self) -> Option<String> {
        self.maybe_named = false;
        self.id.take()
    }

    /// Whether the marker names these bytes as `content`: a swap whose
    /// answer was lost applied.
    pub(crate) fn landed(&self, content: Option<&str>) -> bool {
        self.maybe_named() && content.is_some() && content == self.id()
    }

    /// Whether a swap naming the bytes may have applied unseen.
    pub(crate) fn maybe_named(&self) -> bool {
        self.id.is_some() && self.maybe_named
    }
}
