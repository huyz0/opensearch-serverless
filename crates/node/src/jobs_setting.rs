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
    "How many nodes try each monitor, or list each registry shard when job placement is shard.",
);

/// `serverless.tasks.wait.max` (`OSS_TASKS_WAIT_MAX_SECS`): the longest, in
/// seconds, a `GET /_tasks/{id}?wait_for_completion=true` is held; a longer
/// `timeout` is cut to it.
pub const TASKS_WAIT_MAX: IntSetting = IntSetting::new(
    "serverless.tasks.wait.max",
    300,
    1,
    86_400,
    Scope::Node,
    "The longest, in seconds, that a wait for a task to end is held.",
);

/// `serverless.tasks.per_owner.max` (`OSS_TASKS_PER_OWNER_MAX`): the most
/// background by-query and reindex tasks (`wait_for_completion=false`) one
/// user may have running on a node, by user name. The node holds 32, so 4
/// leaves room for eight users at once; 32 is no cap.
pub const TASKS_PER_OWNER_MAX: IntSetting = IntSetting::new(
    "serverless.tasks.per_owner.max",
    4,
    1,
    32,
    Scope::Node,
    "The most background by-query and reindex tasks one user name may have running on a node.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    JOBS_PLACEMENT.setting(),
    JOBS_CLAIMERS.setting(),
    TASKS_WAIT_MAX.setting(),
    TASKS_PER_OWNER_MAX.setting(),
];
