//! Tenant cost levels as cluster settings: the mode, the default tier, the
//! per-tier budgets and how often levels are stepped, each read from the
//! register once at node start.

use oss_types::settings::{ChoiceSetting, LongSetting, Scope, Setting};

/// `serverless.tenant.levels` (`OSS_TENANT_LEVELS`).
pub const LEVELS: ChoiceSetting = ChoiceSetting::new(
    "serverless.tenant.levels",
    "observe",
    &["off", "observe", "enforce"],
    Scope::Node,
    "How tenant cost levels act: off turns them off, observe records and reports, enforce also slows a tenant over its budget. Read at node start.",
);

/// `serverless.tenant.default_tier` (`OSS_TENANT_DEFAULT_TIER`).
pub const DEFAULT_TIER: ChoiceSetting = ChoiceSetting::new(
    "serverless.tenant.default_tier",
    "",
    &["", "small", "standard", "large"],
    Scope::Node,
    "The tier of an index that sets none; empty takes the mode's own (standard under enforce, large otherwise). Read at node start.",
);

/// `serverless.tenant.budget.large` (`OSS_TENANT_BUDGET_PER_MINUTE`).
pub const BUDGET_PER_MINUTE: LongSetting = LongSetting::new(
    "serverless.tenant.budget.large",
    2_000,
    1,
    100_000_000,
    Scope::Node,
    "The cost units a minute a large-tier tenant may use before its level rises. Read at node start.",
);

/// `serverless.tenant.budget.small` (`OSS_TENANT_BUDGET_SMALL`).
pub const BUDGET_SMALL: LongSetting = LongSetting::new(
    "serverless.tenant.budget.small",
    20,
    1,
    100_000_000,
    Scope::Node,
    "The cost units a minute a small-tier tenant may use before its level rises. Read at node start.",
);

/// `serverless.tenant.budget.standard` (`OSS_TENANT_BUDGET_STANDARD`).
pub const BUDGET_STANDARD: LongSetting = LongSetting::new(
    "serverless.tenant.budget.standard",
    200,
    1,
    100_000_000,
    Scope::Node,
    "The cost units a minute a standard-tier tenant may use before its level rises. Read at node start.",
);

/// `serverless.tenant.tick_millis` (`OSS_TENANT_TICK_MS`).
pub const TICK_MILLIS: LongSetting = LongSetting::new(
    "serverless.tenant.tick_millis",
    10_000,
    10,
    3_600_000,
    Scope::Node,
    "How often tenant levels are stepped, in milliseconds. Read at node start.",
);

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    LEVELS.setting(),
    DEFAULT_TIER.setting(),
    BUDGET_PER_MINUTE.setting(),
    BUDGET_SMALL.setting(),
    BUDGET_STANDARD.setting(),
    TICK_MILLIS.setting(),
];
