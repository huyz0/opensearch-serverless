//! Vector storage mode retained by a writer shard.

use super::Shard;

impl Shard<'_> {
    /// Writes exact-only vectors using binary doc values.
    #[must_use]
    pub fn with_exact_knn(mut self) -> Self {
        self.index_knn = false;
        self.indexer = std::mem::take(&mut self.indexer).with_exact_knn();
        self
    }

    /// The shard's index-level k-NN mode, used with a field's mapping to
    /// select the persisted vector representation.
    pub fn index_knn(&self) -> bool {
        self.index_knn
    }
}
