//! What a query build does with a field the mapping lacks, as
//! `QueryShardContext.failIfFieldMappingNotFound` (server/src/main/java/
//! org/opensearch/index/query/QueryShardContext.java, OpenSearch 3.10.0)
//! decides it: a search builds nothing for it, a stored percolator query is
//! refused, or, under `index.percolator.map_unmapped_fields_as_text`, it is
//! read as a `text` field with the standard analyzer.

use crate::failure::Failure;
use crate::lucene_query::QueryContext;
use crate::mapping::{Fetch, Field, FieldType};
use oss_types::settings::Source;

/// `index.percolator.map_unmapped_fields_as_text`
/// (`PercolatorFieldMapper.INDEX_MAP_UNMAPPED_FIELDS_AS_TEXT_SETTING`): a
/// stored percolator query over a field the mapping lacks reads it as
/// `text` instead of being refused. Java's default, `false`, and like
/// Java's not dynamic: a create checks it and stores it in the descriptor.
pub const MAP_UNMAPPED_AS_TEXT: &str = "index.percolator.map_unmapped_fields_as_text";

/// Whether an index with these settings maps a stored query's unmapped
/// fields as text: only `true` does, as a create accepts only `true` and
/// `false`.
pub fn maps_unmapped_as_text(settings: &dyn Source) -> bool {
    settings.value(MAP_UNMAPPED_AS_TEXT) == Some("true")
}

/// The metadata fields `IndicesModule` and the bundled modules register,
/// which Java's mapper service resolves although no mapping names them.
const METADATA_FIELDS: [&str; 14] = [
    "_id",
    "_index",
    "_routing",
    "_source",
    "_seq_no",
    "_primary_term",
    "_version",
    "_field_names",
    "_ignored",
    "_nested_path",
    "_doc_count",
    "_data_stream_timestamp",
    "_feature",
    "_size",
];

/// The field mode of a query build.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Unmapped {
    /// A search's build: the field is absent, and the builder matches
    /// nothing on it.
    #[default]
    Lenient,
    /// A stored percolator query checked at index time with the setting off:
    /// Java's `query_shard_exception`.
    Refuse,
    /// The setting on: a `text` field with the standard analyzer. The build
    /// is marked volatile, since a later mapping can give the field another
    /// type.
    AsText,
}

/// `TextFieldMapper.Builder(name).build(...)` as Java maps an unmapped field.
static AS_TEXT: Field = Field {
    ty: FieldType::Text,
    analyzer: None,
    search_analyzer: None,
    quote_analyzer: None,
    normalizer: None,
    indexed: true,
    doc_values: false,
    knn: None,
    rank_feature: None,
    fetch: Fetch {
        parent: None,
        ignore_above: None,
        lowercase: false,
        unserved: None,
        stored: false,
        strict_z: false,
        ignore_malformed: false,
        date_format: None,
    },
};

impl<'m> QueryContext<'m> {
    /// The mapped field `name`, as the field mode reads a missing one: none
    /// when lenient, a refusal, or the text field.
    ///
    /// # Errors
    ///
    /// `query_shard_exception` for a missing field under [`Unmapped::Refuse`].
    pub fn field(&self, name: &str) -> Result<Option<&'m Field>, Failure> {
        if let Some(f) = self.mapping.get(name) {
            return Ok(Some(f));
        }
        if METADATA_FIELDS.contains(&name) {
            // Java's mapper service resolves these; each builder handles
            // them itself.
            return Ok(None);
        }
        match self.unmapped {
            Unmapped::Lenient => Ok(None),
            Unmapped::Refuse => Err(Failure::opensearch(
                "query_shard_exception",
                // ALLOC: error path; one message.
                format!("No field mapping can be found for the field with name [{name}]"),
            )),
            Unmapped::AsText => {
                self.mark_volatile();
                Ok(Some(&AS_TEXT))
            }
        }
    }
}

/// `SourceFieldType.termQuery` and `existsQuery`: `_source` is stored, not
/// indexed.
pub(crate) fn refuse_source(field: &str) -> Result<(), Failure> {
    if field == "_source" {
        return Err(Failure::opensearch(
            "query_shard_exception",
            "The _source field is not searchable",
        ));
    }
    Ok(())
}

#[cfg(test)]
#[path = "unmapped_tests.rs"]
mod tests;
