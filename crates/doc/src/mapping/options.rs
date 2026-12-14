//! What a caller of the mapping parse indexes beyond the default.

use super::Mapping;
use super::error::MappingError;
use super::types::FieldType;

/// What a caller of [`Mapping::parse_with`] indexes beyond the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ParseOptions {
    /// `None` disables `knn_vector`. `Some(false)` permits exact-only fields.
    /// `Some(true)` permits ANN fields.
    pub knn: Option<bool>,
    /// Whether a `knn_vector` that names a `model_id` is indexed: the caller
    /// holds the models. Off, such a mapping is unsupported.
    pub knn_models: bool,
    /// Whether a new `knn_vector` with an `hnsw` method on the `faiss` engine
    /// (named, or the default) is accepted and served by the Lucene graph codec
    /// (`serverless.knn.faiss_hnsw.enabled`); off, it is refused as unsupported.
    pub faiss_hnsw: bool,
    /// Whether `nested` objects are indexed (`serverless.nested.enabled`);
    /// off, a mapping with one is unsupported.
    pub nested: bool,
    /// Whether `geo_point` and `geo_shape` fields are indexed (`serverless.geospatial.index_fields`);
    /// off, a mapping with one is unsupported.
    pub geo: bool,
    /// Whether a new `wildcard` field is indexed (`serverless.wildcard.enabled`);
    /// off, a mapping that adds one is unsupported.
    pub wildcard: bool,
    /// Whether `percolator` fields are indexed: the node can check their
    /// queries. Off, a mapping with one is unsupported.
    pub percolator: bool,
    /// Whether a field may name an analyzer the index defines in
    /// `index.analysis`: the caller checks each name against them
    /// ([`Mapping::custom_analyzer_names`]). Off, such a name is unsupported.
    pub custom_analyzers: bool,
}

impl ParseOptions {
    /// A stored mapping: it was checked when it was accepted, so it loads
    /// whatever the node serves now.
    pub const STORED: ParseOptions = ParseOptions {
        knn: Some(true),
        knn_models: true,
        faiss_hnsw: false,
        nested: true,
        geo: true,
        wildcard: true,
        percolator: true,
        custom_analyzers: true,
    };
}

impl Mapping {
    /// A `percolator` field is accepted only by a caller that can check its
    /// queries (ADR 0112): a node built without the reader refuses it.
    pub(super) fn check_percolator(&self, options: ParseOptions) -> Result<(), MappingError> {
        if options.percolator {
            return Ok(());
        }
        match self
            .leaves()
            .into_iter()
            .find(|(_, leaf)| matches!(leaf.ty(), FieldType::Percolator))
        {
            Some((name, _)) => Err(MappingError::unsupported(
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                &format!("field type [percolator] on field [{name}]"),
            )),
            None => Ok(()),
        }
    }
}
