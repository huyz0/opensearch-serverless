//! Whether this node serves search pipelines.

use oss_types::settings::{BoolSetting, Scope, Setting};

/// `serverless.search.pipelines.enabled`: whether the search pipeline routes
/// are served, a search may name a pipeline (or run its index's default), and
/// a create or settings update may set `index.search.default_pipeline`. Off,
/// those paths answer as a path nothing serves and a search reads no default
/// pipeline, so an unused node pays nothing. Default `false`: with it on,
/// every `_search` of a named index reads the index's default pipeline, which
/// costs one shard-0 open when no shard of the index is open yet.
pub const SEARCH_PIPELINES_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.search.pipelines.enabled",
    false,
    Scope::Node,
    "Serve search pipelines and run the pipeline a search names or its index defaults to.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[SEARCH_PIPELINES_ENABLED.setting()];
