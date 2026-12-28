//! The tombstone a no-op writes (`DocumentMapper.createNoopTombstoneDoc`,
//! completed by `InternalEngine.innerNoOp`): no `_id`, the sequence
//! identity, `_version` 1, `_tombstone`, the reason stored as `_source`,
//! and the soft-deletes field.

use lucene_index::index_writer::ExplicitDocument;

use super::builder::Builder;
use super::encode::long_point;
use super::{FieldNumbers, Indexer, MetaField, Stored};
use crate::mapping::MappingError;

impl Indexer {
    /// The no-op tombstone for `seq_no` under `primary_term`, carrying
    /// `reason`.
    ///
    /// # Errors
    ///
    /// The engine refusing a field.
    pub fn noop_tombstone(
        &mut self,
        numbers: &mut dyn FieldNumbers,
        seq_no: i64,
        primary_term: i64,
        reason: &str,
    ) -> Result<ExplicitDocument, MappingError> {
        // ALLOC: one tombstone's fields and the reason's bytes.
        let mut out = Builder::default();
        let n = self.meta(numbers, MetaField::SeqNo)?;
        out.point(n, long_point(seq_no));
        out.doc_value(n, seq_no);
        let n = self.meta(numbers, MetaField::PrimaryTerm)?;
        out.doc_value(n, primary_term);
        let n = self.meta(numbers, MetaField::Version)?;
        out.doc_value(n, 1);
        let n = self.meta(numbers, MetaField::Tombstone)?;
        out.doc_value(n, 1);
        let n = self.meta(numbers, MetaField::Source)?;
        // ALLOC: the reason's bytes, one short text a no-op.
        out.stored(n, Stored::Binary(reason.as_bytes().to_vec()));
        let n = self.meta(numbers, MetaField::SoftDeletes)?;
        out.doc_value(n, 1);
        Ok(out.finish().0)
    }
}
