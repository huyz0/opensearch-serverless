//! How a running search is told to give up: a question asked between shards,
//! and the limits of one request (its cancel flag, `cancel_after_time_interval`
//! and `timeout`) that answer it.

use oss_reader::failure::{Failure, SearchError};
use oss_types::settings::{IntSetting, Scope, Setting};

/// Asks whether a running search should give up: its job was cancelled or its
/// running time is spent. It is read between the shards of a search.
pub type Stop<'a> = &'a (dyn Fn() -> bool + Sync);

/// The error of a search that stopped at a shard boundary.
pub(super) fn cancelled() -> Box<SearchError> {
    // ALLOC: error path; one box.
    Box::new(SearchError::request(
        400,
        Failure::plain("task_cancelled_exception", "the search was cancelled"),
    ))
}

/// `serverless.search.default_timeout_millis`: the `timeout` of a search that
/// names none. Dynamic.
pub const DEFAULT_TIMEOUT_MILLIS: IntSetting = IntSetting::new(
    "serverless.search.default_timeout_millis",
    0,
    0,
    86_400_000,
    Scope::Node,
    "The time, in milliseconds, after which a _search that sets no timeout stops asking further \
     shards and answers what it has with timed_out true; 0 sets no limit.",
)
.dynamic();

/// `serverless.search.cancel_after_millis`: the `cancel_after_time_interval` of
/// a search that names none. Dynamic.
pub const CANCEL_AFTER_MILLIS: IntSetting = IntSetting::new(
    "serverless.search.cancel_after_millis",
    0,
    0,
    86_400_000,
    Scope::Node,
    "The time, in milliseconds, after which a running _search that sets no \
     cancel_after_time_interval is cancelled and answers task_cancelled_exception; 0 sets no limit.",
)
.dynamic();

/// `serverless.search.check_interval_docs`: the documents a collecting loop of
/// a shard scores between two looks at the search's cancel flag and time
/// limits. 0 keeps the engine's own windows (4,096 documents, doubling to a
/// million). Dynamic.
pub const CHECK_INTERVAL_DOCS: IntSetting = IntSetting::new(
    "serverless.search.check_interval_docs",
    0,
    0,
    1_048_576,
    Scope::Node,
    "The documents a shard scores between two checks of the search's cancel \
     flag, cancel_after_time_interval and timeout; 0 keeps the engine's \
     windows of 4,096 documents doubling to a million. A smaller window stops \
     a cancelled search sooner and costs a clock read a window.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    DEFAULT_TIMEOUT_MILLIS.setting(),
    CANCEL_AFTER_MILLIS.setting(),
    CHECK_INTERVAL_DOCS.setting(),
];

pub use oss_reader::stop::{Control, Installed, ShardGuard, current, install, limits_of};

impl<S: oss_blob::BlobStore + 'static> super::SearchService<S> {
    /// The documents a shard of a limited search scores between two checks of
    /// its limits, by the setting: the cluster register's, else the node's,
    /// else 0 (the engine's windows).
    pub(super) fn check_docs(&self) -> i32 {
        self.node_int(&CHECK_INTERVAL_DOCS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_check_interval_is_a_dynamic_node_setting_from_zero_to_a_million() {
        let s = CHECK_INTERVAL_DOCS.setting();
        assert_eq!(s.key, "serverless.search.check_interval_docs");
        assert!(s.dynamic);
        assert_eq!(s.scope, Scope::Node);
        assert!(s.check("0").is_ok() && s.check("1048576").is_ok());
        assert!(s.check("-1").is_err() && s.check("1048577").is_err());
    }
}
