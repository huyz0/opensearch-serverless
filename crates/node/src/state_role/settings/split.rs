//! The settings that say when a state range splits.

use std::time::Duration;

use oss_types::settings::{BoolSetting, LongSetting, Scope, SettingError, Source};

use super::MAX_GROUPS;

/// `serverless.state.split.enabled`: split a range that fills.
pub const SPLIT_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.state.split.enabled",
    false,
    Scope::Node,
    "Let the leader of a state range split it in two when its registers pass \
     `serverless.state.split.percent` of its memory cap. Needs the range map; the boot group \
     never splits.",
);
/// `serverless.state.split.percent`: how full a range is when it splits.
pub const SPLIT_PERCENT: LongSetting = LongSetting::new(
    "serverless.state.split.percent",
    50,
    10,
    90,
    Scope::Node,
    "The share of a state group's byte cap its registers may fill before its leader splits it.",
);
/// `serverless.state.split.check_millis`: how often a leader looks.
pub const SPLIT_CHECK_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.split.check_millis",
    10_000,
    100,
    3_600_000,
    Scope::Node,
    "How often a range leader checks whether its range should split.",
);
/// `serverless.state.split.cooldown_millis`: the pause after a split.
pub const SPLIT_COOLDOWN_MILLIS: LongSetting = LongSetting::new(
    "serverless.state.split.cooldown_millis",
    300_000,
    0,
    86_400_000,
    Scope::Node,
    "How long a range leader leaves a range alone after it split or tried to, so a child that \
     cannot start does not loop.",
);
/// `serverless.state.split.write_rate`: split a range written this fast.
pub const SPLIT_WRITE_RATE: LongSetting = LongSetting::new(
    "serverless.state.split.write_rate",
    0,
    0,
    1_000_000,
    Scope::Node,
    "Entries a second a state range must be written at, on three checks in a row, for its \
     leader to split it at its median written key whatever its size (needs \
     `serverless.state.split.enabled`); 0 turns it off. A split holds the range's writes back \
     for a few seconds, so set it to about half of what one group takes on the cluster's own \
     hosts, measured, not below.",
);
/// The split settings `source` holds.
///
/// # Errors
///
/// A value out of its bounds.
pub(super) fn read(
    source: &dyn Source,
) -> Result<super::super::splitter::SplitSettings, SettingError> {
    let count = |v: i64| usize::try_from(v).unwrap_or(usize::MAX);
    Ok(super::super::splitter::SplitSettings {
        enabled: SPLIT_ENABLED.get(source)?,
        percent: u64::try_from(SPLIT_PERCENT.get(source)?).unwrap_or(50),
        check: Duration::from_millis(
            u64::try_from(SPLIT_CHECK_MILLIS.get(source)?).unwrap_or(10_000),
        ),
        cooldown: Duration::from_millis(
            u64::try_from(SPLIT_COOLDOWN_MILLIS.get(source)?).unwrap_or(300_000),
        ),
        max_groups: count(MAX_GROUPS.get(source)?),
        write_rate: u64::try_from(SPLIT_WRITE_RATE.get(source)?).unwrap_or(0),
    })
}
