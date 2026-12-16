//! The reads that serve a `keyword` field with a normalizer. The field is
//! parsed as [`FieldType::Unsupported`], so every read refuses it unless the
//! read names itself here: its doc values hold the normalised values, which is
//! what stock sorts and aggregates on.

use crate::mapping::{Field, FieldType};

/// A read that serves a normalised keyword as a keyword.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Served {
    /// `sort` by the field.
    Sort,
    /// `exists`.
    Exists,
    /// `docvalue_fields`.
    DocValues,
    /// A `terms` aggregation.
    TermsAgg,
    /// A `cardinality` aggregation.
    CardinalityAgg,
    /// A `value_count` aggregation.
    ValueCountAgg,
    /// `collapse`.
    Collapse,
    /// A `terms` source of a `composite` aggregation.
    Composite,
    /// A `rare_terms` aggregation.
    RareTerms,
    /// A `significant_terms` aggregation.
    SignificantTerms,
    /// `highlight`.
    Highlight,
}

impl Field {
    /// The type `read` sees: `keyword` for a field with a normalizer, whose
    /// doc values are normalised, else the field's own.
    pub(crate) fn read_ty(&self, _read: Served) -> &FieldType {
        if self.normalizer.is_some() {
            &FieldType::Keyword
        } else {
            &self.ty
        }
    }
}
