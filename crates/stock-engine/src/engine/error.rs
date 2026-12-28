//! Why a stock shard refused or failed an operation.

use oss_shard_engine::Refused;

use crate::translog::TranslogError;

/// A stock shard's failure.
#[derive(Debug)]
pub enum EngineError {
    /// The shared engine refused a primary write (version conflict,
    /// mapping, or a Lucene failure it reports so): it took no sequence
    /// number. A replicated operation refused fails the shard instead.
    Refused(Refused),
    /// The translog failed; it is closed and the shard must be failed.
    Translog(TranslogError),
    /// Lucene or the commit failed; the shard must be failed.
    Engine(String),
    /// The shard's files disagree with each other (a commit naming another
    /// translog, a missing commit key).
    Corrupted(String),
    /// A replicated operation of a term above the shard's: the caller
    /// raises the term first ([`super::LocalShard::set_primary_term`]).
    TermAhead {
        /// The operation's term.
        operation: i64,
        /// The shard's term.
        shard: i64,
    },
    /// The shard failed earlier, with this reason, and runs nothing more:
    /// Lucene may hold an operation no translog has (`ensureOpen`).
    Failed(String),
    /// A peer recovery step out of order or out of bounds; the recovery
    /// fails, the shard's files are left as they were.
    Recovery(String),
}

impl std::fmt::Display for EngineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EngineError::Refused(r) => write!(f, "refused: {r:?}"),
            EngineError::Translog(e) => write!(f, "translog: {e}"),
            EngineError::Engine(e) => write!(f, "engine: {e}"),
            EngineError::Corrupted(e) => write!(f, "corrupted: {e}"),
            EngineError::TermAhead { operation, shard } => {
                write!(
                    f,
                    "operation term [{operation}] is above the shard's [{shard}]"
                )
            }
            EngineError::Failed(e) => write!(f, "the shard failed: {e}"),
            EngineError::Recovery(e) => write!(f, "recovery: {e}"),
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
