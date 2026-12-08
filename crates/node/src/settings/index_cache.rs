//! How long the index cache trusts an entry, as a cluster setting read from
//! the register once at node start.

use oss_types::settings::{LongSetting, Scope, Setting};

/// `serverless.index_cache.confirm_millis` (`OSS_INDEX_CONFIRM_MS`).
pub const CONFIRM_MILLIS: LongSetting = LongSetting::new(
    "serverless.index_cache.confirm_millis",
    5_000,
    0,
    86_400_000,
    Scope::Node,
    "How long, in milliseconds, a node trusts a cached index before it reads the change stripe the name hashes to; an update or delete another node makes reaches this node's writes within the window. 0 turns the cache off. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[CONFIRM_MILLIS.setting()];
