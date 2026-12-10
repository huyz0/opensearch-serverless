//! The reindex settings: how many hits one bulk carries and how a bulk
//! refused with a 429 is retried.

use oss_types::settings::{IntSetting, Scope, Setting};

/// `serverless.reindex.bulk_docs`: hits written in one bulk; 1 writes them
/// one at a time.
pub const BULK_DOCS: IntSetting = IntSetting::new(
    "serverless.reindex.bulk_docs",
    500,
    1,
    1_000,
    Scope::Node,
    "How many documents a reindex writes in one bulk (at most a page of 1,000, and 4 MiB of source); 1 writes them one at a time. Read when a reindex starts.",
)
.dynamic();

/// `serverless.reindex.max_retries`: times a bulk's refused items are retried.
pub const MAX_RETRIES: IntSetting = IntSetting::new(
    "serverless.reindex.max_retries",
    11,
    0,
    100,
    Scope::Node,
    "How many times a reindex retries the items of a bulk the node refused with a 429, backing off between tries; 0 fails the reindex at the first refusal. Read when a reindex starts.",
)
.dynamic();

/// `serverless.reindex.retry_backoff_millis`: the first wait, doubling.
pub const RETRY_BACKOFF_MILLIS: IntSetting = IntSetting::new(
    "serverless.reindex.retry_backoff_millis",
    500,
    1,
    60_000,
    Scope::Node,
    "The first wait before a reindex retries refused items, in milliseconds; each retry waits twice as long as the one before, up to 30 seconds. Read when a reindex starts.",
)
.dynamic();

/// `serverless.reindex.max_slices`: the most walks one reindex runs at once.
pub const MAX_SLICES: IntSetting = IntSetting::new(
    "serverless.reindex.max_slices",
    8,
    1,
    32,
    Scope::Node,
    "The most source shards one reindex copies at once (its `slices`, which `auto` sets to this or the shard count, whichever is smaller); a request above it is refused. Each slice holds up to one page and one bulk of source in memory. Read when a reindex starts.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    BULK_DOCS.setting(),
    MAX_RETRIES.setting(),
    RETRY_BACKOFF_MILLIS.setting(),
    MAX_SLICES.setting(),
];

/// What a reindex reads when it starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReindexSettings {
    /// Hits in one bulk, at least 1.
    pub bulk_docs: usize,
    /// Retries of a bulk's refused items.
    pub max_retries: u32,
    /// The first wait, milliseconds.
    pub backoff_millis: u64,
    /// The most slices a reindex may run, at least 1.
    pub max_slices: usize,
}

impl Default for ReindexSettings {
    fn default() -> Self {
        Self {
            bulk_docs: 500,
            max_retries: 11,
            backoff_millis: 500,
            max_slices: 8,
        }
    }
}

/// A reader of the settings as the cluster register and this node hold them,
/// asked each time a reindex starts.
#[cfg(feature = "reader")]
pub fn following<S: oss_blob::BlobStore + 'static>(
    search: &std::sync::Arc<crate::search::SearchService<S>>,
) -> super::ReindexSettingsFn {
    let search = std::sync::Arc::clone(search);
    std::sync::Arc::new(move || ReindexSettings {
        bulk_docs: usize::try_from(search.node_int(&BULK_DOCS)).unwrap_or(1),
        max_retries: u32::try_from(search.node_int(&MAX_RETRIES)).unwrap_or(0),
        backoff_millis: u64::try_from(search.node_int(&RETRY_BACKOFF_MILLIS)).unwrap_or(500),
        max_slices: usize::try_from(search.node_int(&MAX_SLICES)).unwrap_or(1),
    })
}

/// The longest one wait between retries.
pub(super) const MAX_BACKOFF_MILLIS: u64 = 30_000;

/// The most bytes of source one bulk holds (a single larger document goes
/// alone).
pub(super) const BULK_BYTES: usize = 4 << 20;

impl ReindexSettings {
    /// The wait before retry number `attempt` (from 1), milliseconds.
    pub(super) fn wait_millis(&self, attempt: u32) -> u64 {
        self.backoff_millis
            .saturating_mul(1u64 << attempt.saturating_sub(1).min(20))
            .min(MAX_BACKOFF_MILLIS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_doubles_from_the_first_and_stops_at_thirty_seconds() {
        let s = ReindexSettings::default();
        assert_eq!(s.wait_millis(1), 500);
        assert_eq!(s.wait_millis(2), 1_000);
        assert_eq!(s.wait_millis(3), 2_000);
        assert_eq!(s.wait_millis(7), 30_000, "32 s is cut to 30 s");
        assert_eq!(s.wait_millis(100), 30_000);
    }
}
