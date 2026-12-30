//! A follower's get: a follower of cross-cluster replication opens no
//! writer, and everything it holds is published, so a get of it, realtime
//! or not, reads its shard's published commit (docs/specs/replication
//! AC-16).

#[cfg(feature = "reader")]
use std::sync::Arc;

use oss_rest::RestError;
use oss_writer::bulk::{IndexInfo, WriteBlock};
use oss_writer::index::Fetched;

use super::GetService;

/// Reads a document of a follower from its published commit.
#[cfg(feature = "reader")]
pub(crate) trait PublishedGets: Send + Sync {
    /// The live document `id` of incarnation `uuid` of `index` routed by
    /// `routing`, from the published commit of its shard.
    ///
    /// # Errors
    ///
    /// A refusal of the request as the search side answers it (a missing
    /// routing 400, an index gone 404, a full pool 429), and 503 when the
    /// shard could not be read or is another incarnation.
    fn published(
        &self,
        index: &str,
        uuid: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Fetched>, RestError>;
}

impl GetService {
    /// Has a follower's gets read its published commit through `reads`;
    /// only the first call counts.
    #[cfg(feature = "reader")]
    pub(crate) fn set_published(&self, reads: Arc<dyn PublishedGets>) {
        let _ = self.published.set(reads);
    }

    /// The document of `id` when `index` is a follower and its published
    /// commit can be read here: `Some` with what was found, `None` for any
    /// other index, which its writer answers.
    ///
    /// # Errors
    ///
    /// 503 when the shard could not be read.
    pub(super) fn follower_get(
        &self,
        index: &IndexInfo,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Option<Fetched>>, RestError> {
        if index.write_block != WriteBlock::Following {
            return Ok(None);
        }
        #[cfg(feature = "reader")]
        if let Some(reads) = self.published.get() {
            return reads
                .published(&index.name, &index.uuid, id, routing)
                .map(Some);
        }
        // With no search side to read it, the writer path refuses it.
        let _ = (id, routing);
        Ok(None)
    }
}
