//! Index, delete and no-op on a stock shard: on a primary the shared engine
//! plans the write and gives its sequence number; on a replica the primary's
//! sequence identity is kept. Each operation goes to the translog after
//! Lucene took it, as `InternalEngine.index` and `delete` add it.

use oss_doc::fast::{Fast, FastPlan};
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
    /// took no sequence number; a translog failure, which fails the shard;
    /// [`EngineError::Failed`] once it has failed.
    pub fn index(
        &mut self,
        id: &str,
        source: &[u8],
        routing: Option<&str>,
        create: bool,
        expect: &Expect,
    ) -> Result<Written, EngineError> {
        self.index_read(id, source, routing, create, expect, None)
    }

    /// The plan sources can be read against before the shard is locked
    /// ([`LocalShard::read_ahead`]); `None` when every source takes the
    /// complete path or the shard is closed.
    pub fn fast_plan(&mut self) -> Option<FastPlan> {
        self.ensure_open().ok()?;
        self.shard.fast_plan()
    }

    /// `source` of `id` read against `plan` with no shard held, or `None`
    /// when it takes another path ([`oss_shard_engine::Shard::read_ahead`]).
    #[must_use]
    pub fn read_ahead(
        plan: &FastPlan,
        id: &str,
        source: &[u8],
        routing: Option<&str>,
    ) -> Option<Fast> {
        oss_shard_engine::Shard::read_ahead(plan, id, source, routing)
    }

    /// [`LocalShard::index`] with `ahead`, the source already read against
    /// [`LocalShard::fast_plan`]'s plan; read again here when that plan is
    /// no longer current.
    ///
    /// # Errors
    ///
    /// As [`LocalShard::index`].
    pub fn index_read(
        &mut self,
        id: &str,
        source: &[u8],
        routing: Option<&str>,
        create: bool,
        expect: &Expect,
        ahead: Option<Fast>,
    ) -> Result<Written, EngineError> {
        self.ensure_open()?;
        self.commit_merged()?;
        let written = self
            .shard
            .index_read(id, source, routing, create, expect, ahead)?;
        self.dirty = true;
        self.tracker.advance_max_seq_no(written.seq_no);
        let added = self.translog.add(&Operation::Index(IndexOp {
            // ALLOC: the operation's id, routing and source, once a write.
            id: id.to_owned(),
            source: source.to_vec(),
            routing: routing.map(str::to_owned),
            version: written.version,
            auto_generated_id_timestamp: -1,
            seq_no: written.seq_no,
            primary_term: written.primary_term,
        }));
        self.logged(added, written.seq_no)?;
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
        self.ensure_open()?;
        self.commit_merged()?;
        let written = self.shard.delete(id, expect)?;
        self.dirty = true;
        self.tracker.advance_max_seq_no(written.seq_no);
        let added = self.translog.add(&Operation::Delete(DeleteOp {
            // ALLOC: the operation's id and routing, once a write.
            id: id.to_owned(),
            routing: routing.map(str::to_owned),
            version: written.version,
            seq_no: written.seq_no,
            primary_term: written.primary_term,
        }));
        self.logged(added, written.seq_no)?;
        Ok(written)
    }

    /// Applies an operation a primary replicated, keeping its sequence
    /// identity: one this shard processed before changes Lucene no further
    /// but is still logged, as Java's `processButSkipLucene` does; one older
    /// than its id's document is kept as soft-deleted history.
    ///
    /// # Errors
    ///
    /// [`EngineError::TermAhead`] before anything changes; the document
    /// refused (the primary accepted it, so the mapping differs) or the
    /// translog failing, either of which fails the shard.
    pub fn apply(&mut self, op: &Replicated<'_>) -> Result<(), EngineError> {
        self.apply_operation(&to_operation(op))
    }

    /// [`LocalShard::apply`] of a translog operation: a recovery target's
    /// operations come so.
    ///
    /// # Errors
    ///
    /// As [`LocalShard::apply`].
    pub fn apply_operation(&mut self, op: &Operation) -> Result<(), EngineError> {
        self.ensure_open()?;
        let (seq_no, term) = (op.seq_no(), op.primary_term());
        if term > self.shard.primary_term() {
            return Err(EngineError::TermAhead {
                operation: term,
                shard: self.shard.primary_term(),
            });
        }
        self.commit_merged()?;
        self.tracker.advance_max_seq_no(seq_no);
        if !self.tracker.has_processed(seq_no) {
            self.dirty = true;
            if let Err(e) = self.apply_to_lucene(op) {
                return Err(self.fail(e));
            }
        }
        let added = self.translog.add(op);
        self.logged(added, seq_no)
    }

    /// Marks `seq_no` processed once the translog took it; a translog
    /// failure leaves Lucene ahead of it, so the shard fails.
    fn logged<T>(
        &mut self,
        added: Result<T, crate::translog::TranslogError>,
        seq_no: i64,
    ) -> Result<(), EngineError> {
        match added {
            Ok(_) => {
                self.tracker.mark_seq_no_as_processed(seq_no);
                Ok(())
            }
            Err(e) => Err(self.fail(e.into())),
        }
    }

    /// Writes `op` to Lucene with its own sequence identity, as recovery
    /// and a replica do; logs nothing. The caller checks that `op` was not
    /// processed before.
    pub(super) fn apply_to_lucene(&mut self, op: &Operation) -> Result<(), EngineError> {
        match op {
            Operation::Index(i) => {
                let source = std::str::from_utf8(&i.source).map_err(|e| {
                    // ALLOC: error path; one message.
                    EngineError::Corrupted(format!("[{}]'s source: {e}", i.id))
                })?;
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
                self.shard.no_op(n.seq_no, n.primary_term, &n.reason)?;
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
