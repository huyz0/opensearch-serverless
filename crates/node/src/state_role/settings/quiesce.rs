//! `serverless.state.quiesce_ticks` ([ADR 0909] P5).
//!
//! [ADR 0909]: ../../../../../docs/adr/0909-state-groups-sit-on-subsets-and-idle-groups-go-quiet.md

use std::time::Duration;

use oss_types::settings::{LongSetting, Scope, SettingError, Source};

/// `serverless.state.quiesce_ticks`: idle ticks before a data group goes
/// quiet (default 30, three seconds at the default tick); 0 never.
pub const QUIESCE_TICKS: LongSetting = LongSetting::new(
    "serverless.state.quiesce_ticks",
    30,
    0,
    1_000_000,
    Scope::Node,
    "Ticks a state data group's leader must be idle before the group goes quiet: no heartbeats \
     and no timers until a call or message wakes it; default 30 (three seconds); 0 never. \
     The root group never goes quiet. \
     A quiet group still notices a leader whose node left the fleet view, a stuck leader \
     (stall_millis) and a voter's node gone past replace_after_millis.",
);

/// `serverless.state.stall_millis`: how long a replica's driver may sit in
/// one batch, sync or export with its disk finishing nothing before it is
/// stuck ([ADR 0909] P8).
pub const STALL_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.stall_millis",
    5_000,
    100,
    600_000,
    Scope::Node,
    "Milliseconds a state replica's driver may spend in one batch, sync or export with its disk \
     finishing nothing before the replica counts as stuck: it turns calls away and, when it \
     leads, tells its group so another member takes over. At least twice the election timeout.",
);

/// `serverless.state.replace_after_millis`: how long a data group's voter
/// may be on a node gone from the fleet view before it is replaced.
pub const REPLACE_AFTER_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.replace_after_millis",
    600_000,
    0,
    86_400_000,
    Scope::Node,
    "Milliseconds a data group's voter may sit on a node absent from the fleet view before the \
     group's leader moves it to another pool node; 0 never. Group 1 is never changed this way.",
);

/// `serverless.state.replace_max_absent`: more pool nodes absent than this
/// and nothing is replaced.
pub const REPLACE_MAX_ABSENT: LongSetting = LongSetting::new(
    "serverless.state.replace_max_absent",
    3,
    0,
    512,
    Scope::Node,
    "Pool nodes that may be absent from the fleet view at once while voters on them are \
     replaced; above it nothing is replaced, so a zone outage waits for an operator.",
);

/// The stall bound from `source`: at least twice the election timeout, so a
/// stuck verdict never comes faster than a normal failover.
///
/// # Errors
/// A value out of bounds, or a bound under twice the election timeout.
pub(super) fn stall(source: &dyn Source, election_ticks: i64) -> Result<Duration, SettingError> {
    let stall = STALL_MILLIS.get(source)?;
    let election = election_ticks.saturating_mul(super::TICK_MILLIS.get(source)?);
    if stall < election.saturating_mul(2) {
        return Err(SettingError {
            // ALLOC: one refusal at start.
            key: STALL_MILLIS.key().to_owned(),
            message: "must be at least twice the election timeout".to_owned(),
        });
    }
    Ok(Duration::from_millis(u64::try_from(stall).unwrap_or(5_000)))
}

/// When voters on absent nodes are replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Replace {
    /// After how long; `None` never.
    pub after: Option<Duration>,
    /// Pool nodes absent at once, at most, for any replacement.
    pub max_absent: usize,
}

impl Default for Replace {
    fn default() -> Self {
        Self {
            after: Some(Duration::from_secs(600)),
            max_absent: 3,
        }
    }
}

/// The replacement policy from `source`.
///
/// # Errors
/// A value out of bounds.
pub(super) fn replace(source: &dyn Source) -> Result<Replace, SettingError> {
    let after = u64::try_from(REPLACE_AFTER_MILLIS.get(source)?).unwrap_or(0);
    Ok(Replace {
        after: (after > 0).then(|| Duration::from_millis(after)),
        max_absent: usize::try_from(REPLACE_MAX_ABSENT.get(source)?).unwrap_or(0),
    })
}
