//! Open prefetch: the files a cold open reads whole, fetched together.
//!
//! The engine opens a commit by reading its small and pinned files one
//! after another (the commit file, each segment's `.si`, field infos and
//! metadata). [`plan()`] picks those files from the commit's file table and
//! merges neighbours of one blob into ranges; [`Primed::fetch`] reads the
//! ranges in one round; [`crate::EngineStore`] then serves the engine's reads
//! from the bytes until the open returns. See
//! [the spec](../../../../docs/specs/reader-open-prefetch/SPEC.md).

mod plan;
mod primed;

#[cfg(test)]
mod plan_tests;
#[cfg(test)]
mod tests;

#[cfg(test)]
use plan::plan_excluding;
pub use plan::{Member, Range, plan, plan_skipping, planned_bytes};
pub use primed::Primed;

/// Whether the reader stages native Disk HNSW inputs on this cache.
pub fn stages_disk_hnsw(cache: &lucene_store::PageCache) -> bool {
    cfg!(unix) && cache.has_disk() && (1..u64::MAX).contains(&cache.config().local_input_budget)
}

/// Open ranges for this cache, omitting native graph payloads when staging is enabled.
pub fn plan_for_cache(
    files: &crate::shard_files::ShardFiles,
    cache: &lucene_store::PageCache,
    resident: &dyn Fn(&str) -> bool,
    config: &OpenPrefetch,
) -> Vec<Range> {
    let staged = stages_disk_hnsw(cache);
    let page = u64::try_from(cache.config().page_size).unwrap_or(u64::MAX);
    plan::plan_excluding(
        files,
        &|name| cache.is_pinned_name(name),
        resident,
        &|name| staged && (name.ends_with(".dhc") || name.ends_with(".dhn")),
        page,
        config,
    )
}

/// How the open's files are prefetched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenPrefetch {
    /// Whether to prefetch at all; off, an open reads as it always did.
    pub enabled: bool,
    /// Files of one blob at most this many bytes apart are one range.
    pub gap_bytes: u64,
    /// The most bytes of files picked for one open.
    pub max_bytes: u64,
    /// Whether a file the page cache's disk tier already holds is left out
    /// of the fetch: the engine reads it from there.
    pub skip_resident: bool,
}

impl Default for OpenPrefetch {
    fn default() -> Self {
        Self {
            enabled: true,
            gap_bytes: 32 << 10,
            max_bytes: 8 << 20,
            skip_resident: false,
        }
    }
}

impl OpenPrefetch {
    /// No prefetch: the open reads file by file.
    pub fn off() -> Self {
        Self {
            enabled: false,
            ..Self::default()
        }
    }
}

/// The most ranges fetched at once.
pub(crate) const MAX_CONCURRENT: usize = 16;
