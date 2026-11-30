//! Drawing a vector sample from one shard of an index, for training a
//! k-NN model.

use oss_blob::BlobStore;
use oss_reader::failure::SearchError;
use oss_reader::knn::sample::{Reservoir, sample_shard};

use super::SearchService;
use super::open_shard::into_error;

impl<S: BlobStore + 'static> SearchService<S> {
    /// Offers every live vector of `field` in shard `shard` of `index` to
    /// `reservoir`, opening the shard if it is not open.
    ///
    /// # Errors
    ///
    /// The search error an open of the shard answers, or a vector field of
    /// another dimension than the reservoir's.
    pub fn sample_vectors(
        &self,
        index: &str,
        shard: u32,
        field: &str,
        reservoir: &mut Reservoir,
    ) -> Result<(), Box<SearchError>> {
        let held = self.open_shard(index, shard, false).map_err(into_error)?;
        sample_shard(&held.shard, field, reservoir)
            .map_err(|failure| Box::new(SearchError::request(400, failure)))
    }
}

#[cfg(all(test, feature = "reader", feature = "writer"))]
#[path = "search_sample_tests.rs"]
mod tests;
