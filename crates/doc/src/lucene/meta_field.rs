//! The metadata fields every document adds, and the `FieldInfo` each is
//! registered with (`IdFieldMapper`, `SeqNoFieldMapper` and the other
//! metadata field mappers, OpenSearch 3.10).

use lucene_codecs::field_infos::{DocValuesSkipIndexType, DocValuesType, FieldInfo, IndexOptions};

/// The metadata fields, in the order a document adds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetaField {
    /// `_id`: one term and its stored bytes.
    Id,
    /// `_routing`: one term and its stored string, only on a document
    /// indexed with a custom routing value.
    Routing,
    /// `_seq_no`: a long point and numeric doc values.
    SeqNo,
    /// `_primary_term`: numeric doc values.
    PrimaryTerm,
    /// `_source`: stored bytes.
    Source,
    /// `_version`: numeric doc values.
    Version,
    /// `_field_names`: one term a field path.
    FieldNames,
    /// `_ignored`: one term and stored string a field.
    Ignored,
    /// `_nested_path`: one term on a nested object's document.
    NestedPath,
    /// `_tombstone`: numeric doc values 1 on a delete's tombstone.
    Tombstone,
    /// `__soft_deletes`: numeric doc values 1 on a replaced or deleted
    /// document, the engine's soft-deletes field.
    SoftDeletes,
    /// `_feature`: one term a `rank_feature` value, its field's full name,
    /// at the frequency that encodes the value (`FeatureField`).
    Feature,
}

impl MetaField {
    /// The field's name.
    pub fn name(self) -> &'static str {
        match self {
            MetaField::Id => "_id",
            MetaField::Routing => "_routing",
            MetaField::SeqNo => "_seq_no",
            MetaField::PrimaryTerm => "_primary_term",
            MetaField::Source => "_source",
            MetaField::Version => "_version",
            MetaField::FieldNames => "_field_names",
            MetaField::Ignored => "_ignored",
            MetaField::NestedPath => "_nested_path",
            MetaField::Tombstone => "_tombstone",
            MetaField::SoftDeletes => "__soft_deletes",
            MetaField::Feature => "_feature",
        }
    }

    /// The `FieldInfo` the engine registers it with as `number`.
    pub fn field_info(self, number: i32) -> FieldInfo {
        let info = FieldInfo::new(self.name(), number);
        let numeric = |i: FieldInfo| {
            i.with_doc_values(DocValuesType::Numeric, DocValuesSkipIndexType::None, -1)
        };
        match self {
            MetaField::Id
            | MetaField::Routing
            | MetaField::FieldNames
            | MetaField::Ignored
            | MetaField::NestedPath => info
                .with_index_options(IndexOptions::Docs)
                .with_omit_norms(true),
            MetaField::Feature => info
                .with_index_options(IndexOptions::DocsAndFreqs)
                .with_omit_norms(true),
            MetaField::SeqNo => numeric(info).with_points(1, 1, 8),
            MetaField::PrimaryTerm | MetaField::Version | MetaField::Tombstone => numeric(info),
            MetaField::SoftDeletes => numeric(info).with_soft_deletes_field(true),
            MetaField::Source => info,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::MetaField;

    #[test]
    fn the_numeric_meta_fields_have_doc_values_of_no_update() {
        for field in [
            MetaField::SeqNo,
            MetaField::PrimaryTerm,
            MetaField::Version,
            MetaField::Tombstone,
            MetaField::SoftDeletes,
        ] {
            let info = field.field_info(3);
            assert_eq!(info.doc_values_gen, -1, "{}", field.name());
            assert_eq!(info.number, 3);
        }
    }
}
