//! How many write groups of one shard wait on the write log together.

use oss_types::settings::{IntSetting, Scope, Setting};

/// `serverless.write.pipeline_depth` (`OSS_WRITE_PIPELINE_DEPTH`).
pub const PIPELINE_DEPTH: IntSetting = IntSetting::new(
    "serverless.write.pipeline_depth",
    64,
    1,
    64,
    Scope::Node,
    "How many write groups of one shard may wait on the write log together; 1 writes one group at a time. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[PIPELINE_DEPTH.setting()];
