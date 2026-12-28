//! A shard applying an operation recovered from a predecessor's log, as
//! `InternalEngine` applies an operation recovered from a translog: with the
//! sequence number, term and version the operation carries.

use std::sync::Arc;

use crate::plan::UNASSIGNED_SEQ_NO;
use lucene_index::buffered_updates::Term;

use super::{Current, Refused, Shard, document, soft_delete, uid};
use oss_doc::lucene::Meta;
use oss_doc::mapping::MappingError;

/// `SequenceNumbers.UNASSIGNED_PRIMARY_TERM`.
const UNASSIGNED_PRIMARY_TERM: i64 = 0;

/// One recovered operation: a document indexed or deleted, with the
/// sequence identity its writer gave it, or none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recovered<'a> {
    /// The document id.
    pub id: &'a str,
    /// The document source, empty for a deletion.
    pub source: &'a str,
    /// Whether the operation removes the document.
    pub deletion: bool,
    /// Its sequence number, or `-2` (unassigned).
    pub seq_no: i64,
    /// Its primary term, or `0` (unassigned).
    pub primary_term: i64,
    /// Its version.
    pub version: i64,
    /// Its custom routing, if any.
    pub routing: Option<&'a str>,
}

impl Recovered<'_> {
    fn id(&self) -> &str {
        self.id
    }

    fn source(&self) -> &str {
        self.source
    }

    fn is_deletion(&self) -> bool {
        self.deletion
    }

    fn seq_no(&self) -> i64 {
        self.seq_no
    }

    fn primary_term(&self) -> i64 {
        self.primary_term
    }

    fn version(&self) -> i64 {
        self.version
    }

    fn routing(&self) -> Option<&str> {
        self.routing
    }

    fn has_sequence_identity(&self) -> bool {
        self.seq_no != UNASSIGNED_SEQ_NO && self.primary_term != UNASSIGNED_PRIMARY_TERM
    }
}

impl Shard<'_> {
    /// Applies `record` as its writer wrote it, keeping its sequence
    /// number, term and version; one with no sequence identity takes the
    /// next sequence number and version under this shard's term. A record
    /// at or below the sequence number the id already holds is stale and
    /// changes nothing and answers `false`, so a replay over a commit that holds some of its
    /// operations is safe. Takes no conflict check: the predecessor's
    /// writes were checked when it accepted them.
    ///
    /// # Errors
    ///
    /// The document or the mapping refusing it, or the engine failing.
    pub fn apply_recovered(&mut self, record: &Recovered<'_>) -> Result<bool, Refused> {
        let id = record.id();
        let key = uid(id).map_err(Refused::Mapping)?;
        let sequenced = record.has_sequence_identity();
        let current = if sequenced {
            match self.versions.latest(id) {
                Some(current) => Some(current),
                None => self.committed_current(&key)?,
            }
        } else {
            self.current(id, &key)?
        };
        if sequenced && current.is_some_and(|c| c.seq_no >= record.seq_no()) {
            // Stale or already held: only the high-water mark may move.
            self.max_seq_no = self.max_seq_no.max(record.seq_no());
            return Ok(false);
        }
        let seq_no = if sequenced {
            record.seq_no()
        } else {
            self.max_seq_no.saturating_add(1)
        };
        let primary_term = if sequenced {
            record.primary_term()
        } else {
            self.primary_term
        };
        let version = if sequenced {
            record.version()
        } else {
            current.map_or(1, |c| c.version.saturating_add(1))
        };
        let live = current.is_some_and(|c| !c.deleted);
        if record.is_deletion() {
            if live {
                self.indexer
                    .soft_deletes(&mut self.writer)
                    .map_err(Refused::Mapping)?;
            }
            let tombstone = self
                .indexer
                .tombstone(&mut self.writer, id, seq_no, primary_term, version)
                .map_err(Refused::Mapping)?;
            self.before_native_block(std::slice::from_ref(&tombstone), &[])
                .map_err(Refused::Mapping)?;
            // ALLOC: one tombstone a replayed delete.
            let docs = vec![tombstone];
            self.enter_partition(None, false)?;
            if live {
                self.writer.soft_update_explicit_documents(
                    Term::new("_id", key.clone()),
                    docs,
                    &[soft_delete(&key)],
                )
            } else {
                self.writer.add_explicit_documents(docs)
            }
            .map_err(|e| Self::engine(&e))?;
        } else {
            let source = record.source().as_bytes();
            let routing = record.routing();
            let fast = if routing.is_some() {
                None
            } else {
                self.fast
                    .prepare(&self.indexer, &self.mapping, source, &key)
            };
            let parsed = match fast {
                Some(_) => None,
                None => Some(
                    // A logged write was checked when it was accepted: its
                    // percolator value is analysed again where the node can,
                    // and indexed as `failed` where it cannot.
                    document::parse_checked_with_knn(
                        &self.mapping,
                        id,
                        routing,
                        source,
                        match &self.percolator {
                            Some(a) => document::PercolatorPolicy::Replayed(a.as_ref()),
                            None => document::PercolatorPolicy::Trusted,
                        },
                        self.index_knn,
                    )
                    .map_err(Refused::Mapping)?,
                ),
            };
            if let Some(grown) = parsed.as_ref().and_then(|p| p.grown.as_ref()) {
                self.enable_native_flush(super::merge::native_bytes_per_doc(grown.root()) != 0)
                    .map_err(|e| Self::engine(&e))?;
                // ALLOC: the grown mapping, bounded by the total fields limit.
                self.mapping = Arc::new(grown.clone());
                self.fast.invalidate();
            }
            let soft = if live {
                Some(
                    self.indexer
                        .soft_deletes(&mut self.writer)
                        .map_err(Refused::Mapping)?,
                )
            } else {
                None
            };
            let meta = Meta {
                id,
                seq_no,
                primary_term,
                version,
                source,
            };
            let (docs, vectors) = match (fast, &parsed) {
                (Some(f), _) => (
                    f.finish(seq_no, primary_term, version),
                    // ALLOC: no vectors.
                    Vec::new(),
                ),
                (None, Some(parsed)) => self
                    .indexer
                    .block_with_vectors(&mut self.writer, &self.mapping, parsed, &meta, routing)
                    .map_err(Refused::Mapping)?,
                (None, None) => {
                    return Err(Refused::Mapping(MappingError::illegal_state(
                        "no document read",
                    )));
                }
            };
            if docs.is_empty() {
                return Err(Refused::Mapping(MappingError::illegal_state(
                    "no document read",
                )));
            }
            self.enter_partition(Some(source), false)?;
            self.write_block(&key, soft.is_some(), false, docs, vectors)?;
        }
        self.max_seq_no = self.max_seq_no.max(seq_no);
        let now = (self.clock)();
        self.versions.put(
            id,
            Current {
                version,
                seq_no,
                term: primary_term,
                deleted: record.is_deletion(),
            },
            now,
        );
        self.last_write_millis = now;
        Ok(true)
    }
}
