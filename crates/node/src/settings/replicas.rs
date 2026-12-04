//! Whether index admin accepts a replica count above 0.

use oss_types::settings::{BoolSetting, Scope, Setting};

/// `serverless.indices.replicas.accept`: whether `index.number_of_replicas`
/// above 0 is accepted at create, in a template and on `_settings`. Default
/// `true`: stock clients send 1 on every index and template, the count is
/// parsed and dropped (an index always reads back 0, since a shard has one
/// writer and the object store is the durability), and nothing is stored,
/// requested or read, so the cost is nil. Off, a count above 0 is refused
/// with a 501, as before. Follows the cluster register while the node runs.
pub const REPLICAS_ACCEPT: BoolSetting = BoolSetting::new(
    "serverless.indices.replicas.accept",
    true,
    Scope::Node,
    "Accept an index.number_of_replicas above 0 and ignore it, instead of refusing it.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[REPLICAS_ACCEPT.setting()];
