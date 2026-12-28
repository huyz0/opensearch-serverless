//! Why a stock shard refused or failed an operation.

use oss_shard_engine::Refused;

use crate::translog::TranslogError;

/// A stock shard's failure.
#[derive(Debug)]
pub enum EngineError {
    /// The shared engine refused the write (version conflict, mapping):
    /// it took no sequence number, or, on a replica, nothing changed.
    Refused(Refused),
    /// The translog failed; it is closed and the shard must be failed.
    Translog(TranslogError),
    /// Lucene or the commit failed; the shard must be failed.
    Engine(String),
    /// The shard's files disagree with each other (a commit naming another
    /// translog, a missing commit key).
    Corrupted(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Refused(r) => write!(f, "refused: {r:?}"),
            EngineError::Translog(e) => write!(f, "translog: {e}"),
            EngineError::Engine(e) => write!(f, "engine: {e}"),
            EngineError::Corrupted(e) => write!(f, "corrupted: {e}"),
        }
    }
}

impl std::error::Error for EngineError {}

impl From<TranslogError> for EngineError {
    fn from(e: TranslogError) -> Self {
        EngineError::Translog(e)
    }
}

impl From<Refused> for EngineError {
    fn from(e: Refused) -> Self {
        EngineError::Refused(e)
    }
}
