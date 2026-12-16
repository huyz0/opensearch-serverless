//! A shard a reader holds open is checked again against its index's
//! descriptor once the recheck interval has passed, so `index.blocks.read`
//! (and a deleted or restoring index) stops it answering within that interval.
//! The check is the open's own, one descriptor GET, made by the search that
//! finds the interval up; an idle shard makes none.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use oss_blob::BlobStore;
use oss_reader::ReaderError;
use oss_types::settings::{IntSetting, Scope, Setting};

use super::open_shard::{open_failure, set_key};
use super::{Answer, Held, SearchService};

/// `serverless.search.read_block_recheck_millis`: how long a held shard may
/// answer searches before one search reads its index's descriptor again to
/// see whether reads are blocked, the index deleted or being restored. At 0
/// a held shard is never rechecked, so a block set later takes effect when
/// the shard is next opened. The default costs one GET an interval for each
/// held shard a search finds, and none for an idle one; it is provisional,
/// not measured on a loaded node. Dynamic.
pub const READ_BLOCK_RECHECK_MILLIS: IntSetting = IntSetting::new(
    "serverless.search.read_block_recheck_millis",
    30_000,
    0,
    3_600_000,
    Scope::Node,
    "How long, in milliseconds, a shard held open answers searches before a search reads its \
     index's descriptor again to see whether reads are blocked; 0 never rechecks.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[READ_BLOCK_RECHECK_MILLIS.setting()];

impl<S: BlobStore + 'static> SearchService<S> {
    /// `held` if its index still allows reads, checking the descriptor when
    /// the interval is up; the shard is let go and the refusal answered when
    /// it does not. A read that fails is no verdict: the shard answers, and
    /// the next due search asks again.
    pub(super) fn rechecked(
        &self,
        index: &str,
        shard: u32,
        held: Arc<Held<S>>,
    ) -> Result<Arc<Held<S>>, Answer> {
        let every = u64::try_from(self.node_int(&READ_BLOCK_RECHECK_MILLIS)).unwrap_or(0);
        if every == 0 {
            return Ok(held);
        }
        let now = self.now_millis();
        let last = held.checked.load(Ordering::Relaxed);
        // One of the searches that find it due makes the read.
        if now.saturating_sub(last) < every
            || held
                .checked
                .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_err()
        {
            return Ok(held);
        }
        let read = {
            let _timed = oss_blob::cost::timed(oss_blob::cost::Part::Recheck);
            oss_reader::read_descriptor(&self.store, &self.base, index)
        };
        match read {
            Err(
                e @ (ReaderError::ReadBlocked(_) | ReaderError::Deleted | ReaderError::Restoring),
            ) => {
                let gone = self.lock().release(&set_key(index, shard));
                // Dropped with the set's lock released.
                drop(gone);
                Err(open_failure(index, e))
            }
            _ => Ok(held),
        }
    }
}
