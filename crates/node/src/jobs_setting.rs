//! How the shared job loop spreads a plugin's scheduled jobs over nodes.

use oss_types::settings::{ChoiceSetting, IntSetting, Scope, Setting};

/// `serverless.jobs.placement` (`OSS_JOBS_PLACEMENT`): `manifest` (the default)
/// lets each plugin kind's declared discovery decide; `tenant` makes every
/// node list every tenant's jobs; `shard` makes a node list only the registry
/// shards it is one of the claimers of, so listing cost falls with the fleet.
pub const JOBS_PLACEMENT: ChoiceSetting = ChoiceSetting::new(
    "serverless.jobs.placement",
    "manifest",
    &["manifest", "tenant", "shard"],
    Scope::Node,
    "How plugin job kinds are listed across nodes: manifest (each kind's declared discovery), tenant (every node lists every tenant) or shard (each node lists its own registry shards).",
);

/// `serverless.jobs.claimers` (`OSS_JOBS_CLAIMERS`): how many nodes list each
/// registry shard in `shard` placement. 2 survives the loss of one node
/// between lease refreshes; 1 halves the listing cost, and when a claimer
/// leaves, the node that takes the shard over skips one slot of its jobs.
pub const JOBS_CLAIMERS: IntSetting = IntSetting::new(
    "serverless.jobs.claimers",
    2,
    1,
    4,
    Scope::Node,
    "How many nodes list each registry shard when job placement is shard.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[JOBS_PLACEMENT.setting(), JOBS_CLAIMERS.setting()];
