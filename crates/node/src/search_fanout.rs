//! How many shards of one search are asked at once
//! (`serverless.search.fanout.shards`).
//!
//! A search over many shards asks them in waves of this size, one worker
//! each. A larger size shortens a wide index's search by fewer waves, and
//! multiplies the worker threads, the in-flight blob reads and the request
//! buffers one search holds. The number of requests a search makes does not
//! change with it.

use oss_blob::BlobStore;
use oss_types::settings::{IntSetting, Scope, Setting};

use super::SearchService;

/// `serverless.search.fanout.shards`: the most shards one search asks at
/// once. The default is 16, the size of the node's storage buffer pool: a
/// wide cold search roughly halves, and searches queued behind it finish
/// sooner too; past the pool a wider fan-out gains nothing. Dynamic.
pub const FANOUT_SHARDS: IntSetting = IntSetting::new(
    "serverless.search.fanout.shards",
    16,
    1,
    64,
    Scope::Node,
    "The most shards one search asks at the same time. A wider fan-out \
     shortens a search over many shards and uses more threads and memory \
     at once; the number of storage requests is the same.",
)
.dynamic();

/// `serverless.search.segment_slices`: the most collectors a long search of
/// one shard hands its unsearched segments to. 1 searches the segments one
/// after another on the search's own thread, as before. Above 1 a search
/// that has run half a millisecond and has more than a millisecond and a
/// half to go splits what is left across the cores the other searches leave
/// idle (never more slices than that, nor more than a hit's reserved bytes
/// cover). Dynamic; see docs/specs/search-segment-slices.
pub const SEGMENT_SLICES: IntSetting = IntSetting::new(
    "serverless.search.segment_slices",
    1,
    1,
    32,
    Scope::Node,
    "The most slices a long search of one shard hands its unsearched \
     segments to, on cores the other searches leave idle. 1 searches the \
     segments one after another; more shortens a search that has several \
     milliseconds to go and uses more threads. A search holds one more \
     result window per slice. The hits and the storage requests are the \
     same.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[FANOUT_SHARDS.setting(), SEGMENT_SLICES.setting()];

impl<S: BlobStore + 'static> SearchService<S> {
    /// The most shards one search asks at once, by the setting: the
    /// cluster register's, else the node's, else 16.
    pub(super) fn fanout_shards(&self) -> usize {
        usize::try_from(self.node_int(&FANOUT_SHARDS)).map_or(16, |n| n.clamp(1, 64))
    }

    /// Hands the reader the slice count the setting gives now, before a shard
    /// is searched: the cluster register's, else the node's, else 1.
    pub(super) fn apply_segment_slices(&self) {
        let n = usize::try_from(self.node_int(&SEGMENT_SLICES)).map_or(1, |n| n.clamp(1, 32));
        oss_reader::search_slices::set_max_slices(n);
    }
}
