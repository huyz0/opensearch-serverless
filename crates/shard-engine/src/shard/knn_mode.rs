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

    /// Sets `index.knn.advanced.approximate_threshold` on the open writer
    /// ([`crate::knn::WriterFormat::stock_faiss_build_threshold`]): flushes
    /// and merges that start from here on follow it.
    pub fn set_stock_faiss_build_threshold(&mut self, threshold: i32) {
        self.writer.set_stock_faiss_build_threshold(threshold);
    }

    /// The threshold the writer follows now.
    pub fn stock_faiss_build_threshold(&self) -> i32 {
        self.writer.stock_faiss_build_threshold()
    }
}
