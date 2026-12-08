//! The pending repairs register (docs/specs/ebs-repair): which lost
//! holders still have a record to clear. One register, written by
//! conditional swap: one swap a death and one a completion.

use oss_blob::register::ABSENT_GENERATION;
use oss_blob::{BlobError, StateStore, SwapOutcome};
use oss_format::{
    MAX_PENDING, PendingRepair, decode_pending_repairs, encode_pending_repairs, pending_repairs_key,
};

use super::{ATTEMPTS, HoldingsError, HoldingsResult, definite};

/// The longest entry line: a node id, an ephemeral id, an `i64` and three
/// separators.
const MAX_LINE: usize = oss_format::MAX_NODE_ID_BYTES + oss_format::MAX_EPHEMERAL_BYTES + 20 + 3;

/// The buffer the register is read into: its bound of entries and header.
const READ: usize = MAX_PENDING * MAX_LINE + 3;

/// What [`PendingRepairs::add`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Added {
    /// The entry is new, or replaced an earlier death of the same node.
    Added,
    /// The node's entry already names this death or a later one.
    Present,
    /// The register holds [`MAX_PENDING`] entries: try again later.
    Full,
}

/// The pending repairs register of one deployment.
pub struct PendingRepairs<'s> {
    state: &'s dyn StateStore,
    key: String,
}

impl<'s> PendingRepairs<'s> {
    /// The register under `base`.
    ///
    /// # Errors
    ///
    /// [`HoldingsError::Refused`] for a bad base.
    pub fn new(state: &'s dyn StateStore, base: &str) -> HoldingsResult<Self> {
        let key = pending_repairs_key(base).map_err(HoldingsError::Refused)?;
        Ok(Self { state, key })
    }

    /// The entries and the register's generation ([`ABSENT_GENERATION`]
    /// and none when it was never written).
    ///
    /// # Errors
    ///
    /// The store's error, or [`HoldingsError::Corrupt`].
    pub fn read(&self) -> HoldingsResult<(u64, Vec<PendingRepair>)> {
        // ALLOC: one read buffer, the register's bound.
        let mut buf = vec![0u8; READ.min(self.state.max_value())];
        match self.state.read(&self.key, &mut buf) {
            Ok(None) => Ok((ABSENT_GENERATION, Vec::new())),
            Ok(Some(read)) => {
                let bytes = buf.get(..read.len).unwrap_or(&[]);
                let entries = decode_pending_repairs(bytes).map_err(HoldingsError::Corrupt)?;
                Ok((read.generation, entries))
            }
            Err(e) => Err(HoldingsError::Store(e)),
        }
    }

    /// Adds `entry`, which the caller found owning the node's record (the
    /// owner probe is the authority): a node's entry naming another process
    /// is replaced. After an ambiguous error whose swap applied, the retry
    /// finds the entry and answers [`Added::Present`].
    ///
    /// # Errors
    ///
    /// As [`PendingRepairs::read`], [`HoldingsError::Refused`] for a bad id,
    /// and the store's last error after [`ATTEMPTS`] swaps that did not apply.
    pub fn add(&self, entry: &PendingRepair) -> HoldingsResult<Added> {
        self.change(|entries| {
            match entries.binary_search_by(|e| e.node_id.cmp(&entry.node_id)) {
                Ok(at) => {
                    let Some(old) = entries.get_mut(at) else {
                        return Some(Added::Present);
                    };
                    if old.ephemeral_id == entry.ephemeral_id {
                        return Some(Added::Present);
                    }
                    old.clone_from(entry);
                }
                Err(at) => {
                    if entries.len() >= MAX_PENDING {
                        return Some(Added::Full);
                    }
                    entries.insert(at, entry.clone());
                }
            }
            None
        })
        .map(|outcome| outcome.unwrap_or(Added::Added))
    }

    /// Removes `node`'s entry if it names `ephemeral`. True when this call
    /// removed it; false when none was there, which may follow this call's
    /// own swap whose answer was lost: either way it is not there now.
    ///
    /// # Errors
    ///
    /// As [`PendingRepairs::add`].
    pub fn remove(&self, node: &str, ephemeral: &str) -> HoldingsResult<bool> {
        self.change(|entries| {
            let before = entries.len();
            entries.retain(|e| !(e.node_id == node && e.ephemeral_id == ephemeral));
            (entries.len() == before).then_some(false)
        })
        .map(|outcome| outcome.unwrap_or(true))
    }

    /// Reads, lets `edit` change the entries (`Some` ends with no write),
    /// and swaps the result in, again on a conflict or an ambiguous error.
    fn change<T>(
        &self,
        mut edit: impl FnMut(&mut Vec<PendingRepair>) -> Option<T>,
    ) -> HoldingsResult<Option<T>> {
        let mut last = BlobError::Conflict;
        for _ in 0..ATTEMPTS {
            let (generation, mut entries) = self.read()?;
            if let Some(done) = edit(&mut entries) {
                return Ok(Some(done));
            }
            let value = encode_pending_repairs(&entries).map_err(HoldingsError::Refused)?;
            match self.state.swap(&self.key, generation, value.as_bytes()) {
                Ok(SwapOutcome::Applied(_)) => return Ok(None),
                Ok(SwapOutcome::Conflict(_)) => last = BlobError::Conflict,
                Err(e) if definite(&e) => return Err(HoldingsError::Store(e)),
                Err(e) => last = e,
            }
        }
        Err(HoldingsError::Store(last))
    }
}
