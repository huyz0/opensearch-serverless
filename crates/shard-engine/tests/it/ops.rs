//! Recovered operations for the tests, built as a write-log record is:
//! owned text and the same constructors, applied with `replay`.

use oss_shard_engine::{MATCH_ANY, Recovered, Refused, Shard, UNASSIGNED_SEQ_NO};

/// One recovered operation, owning its text.
pub struct Op {
    id: String,
    source: String,
    deletion: bool,
    seq_no: i64,
    primary_term: i64,
    version: i64,
    routing: Option<String>,
}

impl Op {
    /// A document indexed with its sequence identity.
    pub fn index(
        id: impl Into<String>,
        source: impl Into<String>,
        seq_no: i64,
        primary_term: i64,
        version: i64,
    ) -> Self {
        Op {
            id: id.into(),
            source: source.into(),
            deletion: false,
            seq_no,
            primary_term,
            version,
            routing: None,
        }
    }

    /// A document indexed with no sequence identity.
    pub fn index_unsequenced(id: impl Into<String>, source: impl Into<String>) -> Self {
        Self::index(id, source, UNASSIGNED_SEQ_NO, 0, MATCH_ANY)
    }

    /// A document deleted with its sequence identity.
    pub fn deletion(id: impl Into<String>, seq_no: i64, primary_term: i64, version: i64) -> Self {
        Op {
            deletion: true,
            ..Self::index(id, "", seq_no, primary_term, version)
        }
    }

    /// The operation with custom routing.
    ///
    /// # Errors
    ///
    /// Never; a `Result` as the write-log record's constructor gives.
    pub fn with_routing(mut self, routing: Option<&str>) -> Result<Self, String> {
        self.routing = routing.map(str::to_owned);
        Ok(self)
    }

    fn recovered(&self) -> Recovered<'_> {
        Recovered {
            id: &self.id,
            source: &self.source,
            deletion: self.deletion,
            seq_no: self.seq_no,
            primary_term: self.primary_term,
            version: self.version,
            routing: self.routing.as_deref(),
        }
    }
}

/// Applying an [`Op`] to a shard.
pub trait Replay {
    /// [`Shard::apply_recovered`] of `op`.
    fn replay(&mut self, op: &Op) -> Result<bool, Refused>;
}

impl Replay for Shard<'_> {
    fn replay(&mut self, op: &Op) -> Result<bool, Refused> {
        self.apply_recovered(&op.recovered())
    }
}
