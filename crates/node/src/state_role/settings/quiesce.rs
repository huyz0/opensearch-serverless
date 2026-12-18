//! `serverless.state.quiesce_ticks` ([ADR 0909] P5).
//!
//! [ADR 0909]: ../../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use oss_types::settings::{LongSetting, Scope};

/// `serverless.state.quiesce_ticks`: idle ticks before a data group goes
/// quiet; 0 never.
pub const QUIESCE_TICKS: LongSetting = LongSetting::new(
    "serverless.state.quiesce_ticks",
    0,
    0,
    1_000_000,
    Scope::Node,
    "Ticks a state data group's leader must be idle before the group goes quiet: no heartbeats \
     and no timers until a call or message wakes it; 0 never. The root group never goes quiet. \
     Off by default: a quiet group notices a leader whose node left the fleet view, but not a \
     wedged leader on a live node or a lost follower, until something calls it.",
);
