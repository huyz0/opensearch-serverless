//! How many distinct terms a field may have for a published commit to carry
//! a term filter of it in the pruning digest.

use oss_types::settings::{IntSetting, Scope, Setting};

/// `serverless.search.prune.bloom_max_terms`.
pub const BLOOM_MAX_TERMS: IntSetting = IntSetting::new(
    "serverless.search.prune.bloom_max_terms",
    256,
    0,
    512,
    Scope::Node,
    "The most distinct terms a keyword or text field may have in a commit for \
     the pruning digest to carry a Bloom filter of them; 0 writes no filter. \
     Dynamic: applied at the next publish.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[BLOOM_MAX_TERMS.setting()];
