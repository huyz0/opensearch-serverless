//! What a shard needs beyond a serverless primary's path when another
//! engine keeps the sequence numbers (the stock engine, ADR 0218): a no-op
//! tombstone for a sequence number with no document, a new primary term on
//! promotion, and a commit whose checkpoints and ids that engine gives.

use lucene_codecs::stored_fields::{FieldValue, StoredField};
use lucene_index::deletion_policy::IndexDeletionPolicy;
use oss_doc::lucene::Meta;

use super::{Recovered, Refused, Shard};

/// The commit user data an engine with its own translog and checkpoint
/// tracker gives a commit, as `InternalEngine.commitIndexWriter` writes it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitPoint {
    /// `local_checkpoint`: the processed checkpoint when the commit started.
    pub local_checkpoint: i64,
    /// `max_seq_no`: the highest sequence number the engine has seen.
    pub max_seq_no: i64,
    /// `translog_uuid`.
    pub translog_uuid: String,
    /// `history_uuid`.
    pub history_uuid: String,
    /// `min_retained_seq_no`: the lowest sequence number soft deletes keep.
    pub min_retained_seq_no: i64,
    /// `max_unsafe_auto_id_timestamp`.
    pub max_unsafe_auto_id_timestamp: i64,
}

impl Shard<'_> {
    /// Writes the no-op tombstone for `seq_no` under `primary_term`
    /// (`InternalEngine.innerNoOp`). Whether the sequence number was
    /// processed before is the caller's check: its tracker knows.
    ///
    /// # Errors
    ///
    /// The engine refusing the document.
    pub fn no_op(&mut self, seq_no: i64, primary_term: i64, reason: &str) -> Result<(), Refused> {
        let tombstone = self
            .indexer
            .noop_tombstone(&mut self.writer, seq_no, primary_term, reason)
            .map_err(Refused::Mapping)?;
        self.before_native_block(std::slice::from_ref(&tombstone), &[])
            .map_err(Refused::Mapping)?;
        self.enter_partition(None, false)?;
        // ALLOC: one tombstone a no-op.
        self.writer
            .add_explicit_documents(vec![tombstone])
            .map_err(|e| Self::engine(&e))?;
        self.max_seq_no = self.max_seq_no.max(seq_no);
        self.last_write_millis = (self.clock)();
        Ok(())
    }

    /// The commit user data every later commit takes, a refresh inside a
    /// realtime get or a count included; `None` returns to a primary's own
    /// numbering.
    pub fn set_commit_point(&mut self, point: Option<CommitPoint>) {
        self.commit_point = point;
    }

    /// The primary term new writes take, raised on a promotion.
    pub fn set_primary_term(&mut self, primary_term: i64) {
        self.primary_term = primary_term;
    }

    /// The primary term new writes take.
    #[must_use]
    pub fn primary_term(&self) -> i64 {
        self.primary_term
    }

    /// Runs `policy` over the commits the writer holds now and after every
    /// later commit (`revisitIndexDeletionPolicy`), as a global checkpoint
    /// that moved may make a newer commit the safe one.
    ///
    /// # Errors
    ///
    /// The policy refusing the commits, or a file not deleting.
    pub fn set_deletion_policy(
        &mut self,
        policy: std::sync::Arc<dyn IndexDeletionPolicy>,
    ) -> Result<(), String> {
        self.writer
            .set_index_deletion_policy(policy)
            // ALLOC: error path; one message.
            .map_err(|e| e.to_string())
    }

    /// `addStaleOpToLucene`: an operation older than the one its id holds,
    /// written already soft-deleted so the shard's history has it and no
    /// reader sees it.
    pub(super) fn add_stale(&mut self, record: &Recovered<'_>, key: &[u8]) -> Result<(), Refused> {
        if record.deletion {
            let tombstone = self
                .indexer
                .tombstone(
                    &mut self.writer,
                    record.id,
                    record.seq_no,
                    record.primary_term,
                    record.version,
                )
                .map_err(Refused::Mapping)?;
            self.before_native_block(std::slice::from_ref(&tombstone), &[])
                .map_err(Refused::Mapping)?;
            self.enter_partition(None, false)?;
            // ALLOC: one tombstone a stale delete.
            self.writer
                .add_explicit_documents(vec![tombstone])
                .map_err(|e| Self::engine(&e))?;
        } else {
            let source = record.source.as_bytes();
            let parsed = self.parse_logged(record.id, record.routing, source)?;
            let meta = Meta {
                id: record.id,
                seq_no: record.seq_no,
                primary_term: record.primary_term,
                version: record.version,
                source,
            };
            let (mut docs, vectors) = self
                .indexer
                .block_with_vectors(
                    &mut self.writer,
                    &self.mapping,
                    &parsed,
                    &meta,
                    record.routing,
                )
                .map_err(Refused::Mapping)?;
            let soft = self
                .indexer
                .soft_deletes(&mut self.writer)
                .map_err(Refused::Mapping)?;
            for doc in &mut docs {
                // ALLOC: one doc value a document of the block.
                doc.fields.doc_values.push(StoredField {
                    field_number: soft,
                    value: FieldValue::Long(1),
                });
            }
            self.enter_partition(Some(source), false)?;
            self.write_block(key, false, false, docs, vectors)?;
        }
        self.last_write_millis = (self.clock)();
        Ok(())
    }
}
