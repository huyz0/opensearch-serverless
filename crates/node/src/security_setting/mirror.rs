//! Where a node's security configuration comes from, and how a route node
//! trusts the stock cluster's security config mirror (ADR 0218, section 10).

use oss_types::settings::{ChoiceSetting, IntSetting, Scope, Setting, StrSetting};

/// `serverless.security.source`: dynamic.
pub const SOURCE: ChoiceSetting = ChoiceSetting::new(
    "serverless.security.source",
    "native",
    &["native", "stock"],
    Scope::Node,
    "Where the security configuration comes from: `native`, this cluster's own document sets, or `stock`, the security config mirror a member of the stock cluster at `serverless.stock.base` writes. Under `stock` the configuration cannot be changed here.",
)
.dynamic();

/// `serverless.security.mirror_max_age_seconds`: dynamic.
pub const MIRROR_MAX_AGE: IntSetting = IntSetting::new(
    "serverless.security.mirror_max_age_seconds",
    300,
    180,
    3600,
    Scope::Node,
    "How old the mirror's last good read of the stock cluster may be before every request is refused, in seconds, plus a 30 s allowance for clocks. At least three of the writer's 60 s heartbeats.",
)
.dynamic();

/// `serverless.security.mirror_max_body_bytes`: dynamic.
pub const MIRROR_MAX_BODY: IntSetting = IntSetting::new(
    "serverless.security.mirror_max_body_bytes",
    16 << 20,
    64 << 10,
    64 << 20,
    Scope::Node,
    "The largest mirror body a node reads, in bytes; a larger one refuses every request.",
)
.dynamic();

/// `serverless.security.stock_cluster_uuid`: dynamic.
pub const STOCK_CLUSTER_UUID: StrSetting = StrSetting::new(
    "serverless.security.stock_cluster_uuid",
    "",
    Scope::Node,
    "The uuid of the stock cluster whose mirror is trusted. Until it is set, or when the mirror names another, every request is refused and health names the mirror's uuid.",
)
.dynamic();

/// The settings above, for the registry.
pub static SETTINGS: &[&Setting] = &[
    SOURCE.setting(),
    MIRROR_MAX_AGE.setting(),
    MIRROR_MAX_BODY.setting(),
    STOCK_CLUSTER_UUID.setting(),
];
