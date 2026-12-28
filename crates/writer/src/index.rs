//! A shard's index and delete operations as `InternalEngine` runs them on
//! a primary: the shared engine of `oss-shard-engine`, plus the parts only
//! the serverless writer has, which read or write the bucket's formats:
//! the pruning digest a published manifest carries ([`Digested`]) and the
//! replay of a predecessor's write-log record ([`ReplayWal`]).

mod digest;
mod digest_geo;

pub use digest::Digested;
pub use oss_shard_engine::*;

use oss_format::WalRecord;

/// Applying a predecessor's write-log record to a shard.
pub trait ReplayWal {
    /// Applies `record` as the predecessor wrote it ([`Shard::apply_recovered`]):
    /// `true` when it changed the shard, `false` when the shard already held
    /// it.
    ///
    /// # Errors
    ///
    /// The document or the mapping refusing it, or the engine failing.
    fn replay(&mut self, record: &WalRecord<'_>) -> Result<bool, Refused>;
}

impl ReplayWal for Shard<'_> {
    fn replay(&mut self, record: &WalRecord<'_>) -> Result<bool, Refused> {
        self.apply_recovered(&Recovered {
            id: record.id(),
            source: record.source(),
            deletion: record.is_deletion(),
            seq_no: record.seq_no(),
            primary_term: record.primary_term(),
            version: record.version(),
            routing: record.routing(),
        })
    }
}
