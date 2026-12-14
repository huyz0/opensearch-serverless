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

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    DEFAULT_TIMEOUT_MILLIS.setting(),
    CANCEL_AFTER_MILLIS.setting(),
    oss_reader::stop::CHECK_INTERVAL_DOCS.setting(),
];

pub use oss_reader::stop::{Control, Installed, ShardGuard, current, install, limits_of};

impl<S: oss_blob::BlobStore + 'static> super::SearchService<S> {
    /// Hands the reader the documents between two checks of a limited search
    /// inside a shard, by the setting: the cluster register's, else the node's,
    /// else 0 (the engine's windows).
    pub(super) fn apply_check_docs(&self) {
        let n = self.node_int(&oss_reader::stop::CHECK_INTERVAL_DOCS);
        oss_reader::stop::set_check_docs(n);
    }
}
