//! Index, delete and no-op on a stock shard: on a primary the shared engine
//! plans the write and gives its sequence number; on a replica the primary's
//! sequence identity is kept. Each operation goes to the translog after
//! Lucene took it, as `InternalEngine.index` and `delete` add it.

use oss_shard_engine::{Expect, Recovered, Written};

use super::{EngineError, LocalShard};
use crate::translog::{DeleteOp, IndexOp, NoOp, Operation};

/// An operation a primary replicated, with its sequence identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replicated<'a> {
    /// A document indexed.
    Index {
        /// The document id.
        id: &'a str,
        /// The source, as the primary indexed it.
        source: &'a [u8],
        /// Custom routing, if any.
        routing: Option<&'a str>,
        /// The sequence number.
        seq_no: i64,
        /// The primary term.
        primary_term: i64,
        /// The version after the write.
        version: i64,
        /// The auto-generated id's timestamp, or -1.
        auto_generated_id_timestamp: i64,
    },
    /// A document deleted.
    Delete {
        /// The document id.
        id: &'a str,
        /// Custom routing, if any.
        routing: Option<&'a str>,
        /// The sequence number.
        seq_no: i64,
        /// The primary term.
        primary_term: i64,
        /// The version after the delete.
        version: i64,
    },
    /// A sequence number used without a document.
    NoOp {
        /// The sequence number.
        seq_no: i64,
        /// The primary term.
        primary_term: i64,
        /// Why.
        reason: &'a str,
    },
}

impl LocalShard<'_> {
    /// Indexes `source` as `id` on a primary (`op_type=create` when
    /// `create`), checked against `expect`.
    ///
    /// # Errors
    ///
    /// [`EngineError::Refused`] for a conflict or a refused document, which
    /// took no sequence number; a translog failure, after which the shard
    /// must be failed.
    pub fn index(
        &mut self,
        id: &str,
        source: &[u8],
        routing: Option<&str>,
        create: bool,
        expect: &Expect,
    ) -> Result<Written, EngineError> {
        let written = self
            .shard
            .index_routed(id, source, routing, create, expect)?;
        self.tracker.advance_max_seq_no(written.seq_no);
        self.translog.add(&Operation::Index(IndexOp {
            // ALLOC: the operation's id, routing and source, once a write.
            id: id.to_owned(),
            source: source.to_vec(),
            routing: routing.map(str::to_owned),
            version: written.version,
            auto_generated_id_timestamp: -1,
            seq_no: written.seq_no,
            primary_term: written.primary_term,
        }))?;
        self.tracker.mark_seq_no_as_processed(written.seq_no);
        Ok(written)
    }

    /// Deletes `id` on a primary, checked against `expect`. A delete of a
    /// missing id still takes a sequence number (`not_found`).
    ///
    /// # Errors
    ///
    /// As [`LocalShard::index`].
    pub fn delete(
        &mut self,
        id: &str,
        routing: Option<&str>,
        expect: &Expect,
    ) -> Result<Written, EngineError> {
        let written = self.shard.delete(id, expect)?;
        self.tracker.advance_max_seq_no(written.seq_no);
        self.translog.add(&Operation::Delete(DeleteOp {
            // ALLOC: the operation's id and routing, once a write.
            id: id.to_owned(),
            routing: routing.map(str::to_owned),
            version: written.version,
            seq_no: written.seq_no,
            primary_term: written.primary_term,
        }))?;
        self.tracker.mark_seq_no_as_processed(written.seq_no);
        Ok(written)
    }

    /// Applies an operation a primary replicated, keeping its sequence
    /// identity: one this shard processed before changes Lucene no further
    /// but is still logged, as Java's `processButSkipLucene` does.
    ///
    /// # Errors
    ///
    /// The document refused (the primary accepted it, so the mapping
    /// differs) or the translog failing: either fails the shard.
    pub fn apply(&mut self, op: &Replicated<'_>) -> Result<(), EngineError> {
        let op = to_operation(op);
        let seq_no = op.seq_no();
        self.tracker.advance_max_seq_no(seq_no);
        if !self.tracker.has_processed(seq_no) {
            self.apply_to_lucene(&op)?;
        }
        self.translog.add(&op)?;
        self.tracker.mark_seq_no_as_processed(seq_no);
        Ok(())
    }

    /// Writes `op` to Lucene with its own sequence identity, as recovery
    /// and a replica do; logs nothing.
    pub(super) fn apply_to_lucene(&mut self, op: &Operation) -> Result<(), EngineError> {
        match op {
            Operation::Index(i) => {
                let source = std::str::from_utf8(&i.source)
                    .map_err(|e| EngineError::Corrupted(format!("[{}]'s source: {e}", i.id)))?;
                self.shard.apply_recovered(&Recovered {
                    id: &i.id,
                    source,
                    deletion: false,
                    seq_no: i.seq_no,
                    primary_term: i.primary_term,
                    version: i.version,
                    routing: i.routing.as_deref(),
                })?;
            }
            Operation::Delete(d) => {
                self.shard.apply_recovered(&Recovered {
                    id: &d.id,
                    source: "",
                    deletion: true,
                    seq_no: d.seq_no,
                    primary_term: d.primary_term,
                    version: d.version,
                    routing: d.routing.as_deref(),
                })?;
            }
            Operation::NoOp(n) => {
                if !self.tracker.has_processed(n.seq_no) {
                    self.shard.no_op(n.seq_no, n.primary_term, &n.reason)?;
                }
            }
        }
        Ok(())
    }
}

fn to_operation(op: &Replicated<'_>) -> Operation {
    // ALLOC: one operation's id, routing and source, once a replicated write.
    match *op {
        Replicated::Index {
            id,
            source,
            routing,
            seq_no,
            primary_term,
            version,
            auto_generated_id_timestamp,
        } => Operation::Index(IndexOp {
            id: id.to_owned(),
            source: source.to_vec(),
            routing: routing.map(str::to_owned),
            version,
            auto_generated_id_timestamp,
            seq_no,
            primary_term,
        }),
        Replicated::Delete {
            id,
            routing,
            seq_no,
            primary_term,
            version,
        } => Operation::Delete(DeleteOp {
            id: id.to_owned(),
            routing: routing.map(str::to_owned),
            version,
            seq_no,
            primary_term,
        }),
        Replicated::NoOp {
            seq_no,
            primary_term,
            reason,
        } => Operation::NoOp(NoOp {
            seq_no,
            primary_term,
            reason: reason.to_owned(),
        }),
    }
}
