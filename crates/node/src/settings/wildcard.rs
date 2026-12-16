//! Whether this node's index admin accepts a new `wildcard` field in a mapping.

use oss_types::settings::{BoolSetting, IntSetting, Scope, Setting};

/// `serverless.wildcard.enabled`: whether a create-index or put-mapping
/// request may add a `wildcard` field. Default `false`: the field's values
/// are written in the trigram block format, a format only a Rust node reads,
/// and its index costs write CPU and segment bytes, so a new index opts in
/// until the cost is measured on the target workload. Off, a mapping that adds
/// one is refused as unsupported; a field an index already has keeps being
/// served and accepting writes.
pub(crate) const WILDCARD_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.wildcard.enabled",
    false,
    Scope::Node,
    "Accept a new wildcard field in a mapping and write its values in the trigram block format.",
);

/// `index.serverless.wildcard.block_shift`: the power of two of the documents a
/// `wildcard` field's trigram block holds. Set at create and final: a larger
/// block is a smaller index and a slower selective search. A field's merges
/// keep the shift its segments were written with.
pub(crate) const BLOCK_SHIFT: IntSetting = IntSetting::new(
    "index.serverless.wildcard.block_shift",
    5,
    0,
    10,
    Scope::Index,
    "Documents a wildcard field's trigram block holds, as a power of two; final once the index exists.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[WILDCARD_ENABLED.setting(), BLOCK_SHIFT.setting()];
