//! The options of a [`Spec`], each a builder method.

use lucene_codecs::field_infos::VectorSimilarityFunction;

use super::Spec;

impl Spec {
    /// Maps a `keyword` field `e` that no document has a value for.
    pub fn with_empty_keyword(mut self) -> Self {
        self.empty_keyword = true;
        self
    }

    /// Adds the `geo_point` field `g` ([`doc_geo`](super::doc_geo)).
    pub fn with_geo(mut self) -> Self {
        self.geo = true;
        self
    }

    /// Adds the `double` field `d` and the `float` field `f`.
    pub fn with_decimals(mut self) -> Self {
        self.decimals = true;
        self
    }

    /// Commits after every `docs` documents.
    pub fn segments_of(mut self, docs: usize) -> Self {
        self.docs_per_segment = docs.max(1);
        self
    }

    /// Adds `n` keyword fields, `k0` to `k<n-1>`.
    pub fn with_keywords(mut self, n: usize) -> Self {
        self.keywords = n;
        self
    }

    /// Adds `n` text fields, `x0` to `x<n-1>`.
    pub fn with_texts(mut self, n: usize) -> Self {
        self.texts = n;
        self
    }

    /// Adds the 3-dimensional vector field `v`, one document in five without a value.
    pub fn with_vectors(mut self, similarity: VectorSimilarityFunction) -> Self {
        self.vectors = Some(similarity);
        self
    }

    /// Gives the vector field `dimension` components, drawn from a fixed
    /// generator ([`spec_vector`](super::spec_vector)), for a test that needs a realistic size.
    pub fn with_vector_dimension(mut self, dimension: usize) -> Self {
        self.vector_dimension = dimension;
        self
    }

    /// Gives the index these settings, a JSON object of flat dotted keys.
    pub fn with_settings(mut self, json: &str) -> Self {
        json.clone_into(&mut self.settings);
        self
    }

    /// Writes each segment as separate files rather than a compound file.
    pub fn separate_files(mut self) -> Self {
        self.compound = false;
        self
    }

    /// Pads each `_source` with `bytes` bytes.
    pub fn padded(mut self, bytes: usize) -> Self {
        self.source_padding = bytes;
        self
    }

    /// Adds the multi-valued `long` field `mv` ([`doc_multi`](super::doc_multi)).
    pub fn with_multi_values(mut self) -> Self {
        self.multi = true;
        self
    }
}
