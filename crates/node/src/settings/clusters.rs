//! Several serverless clusters behind one endpoint (spec
//! `docs/specs/serverless-clusters`): the slot map, each cluster's origin
//! and this cluster's id, as dynamic cluster settings. Their values are
//! read by [`oss_format::SlotMap`] and [`oss_format::Origins`]; an update
//! that names one is judged against the value it replaces
//! ([`oss_format::judge_cluster_values`]) in the attempt that swaps the
//! register.

use oss_format::{
    ClusterSettings, ClusterValues, ORIGINS_KEY, Origins, SELF_KEY, SLOTS_KEY, SlotMap,
};
use oss_types::settings::{IntSetting, Scope, Setting, Source, StrSetting};

use super::clusters_fence::MAP_MAX_AGE;

/// `serverless.clusters.slots`: which cluster owns each slot.
pub(crate) const SLOTS: StrSetting = StrSetting::new(
    "serverless.clusters.slots",
    "",
    Scope::Node,
    "The slot map of several serverless clusters behind one endpoint: <epoch>;<separator>;<lo>-<hi>=<owner>[><target>[!]][@<gained millis>];... covering slots 0 to 16383, `!` marking a frozen move. A change must raise the epoch, keep the separator, and give each slot only to its owner or its target; a move ends at its target only once frozen, a slot freezes only while it already moves to that target, and a frozen move thaws before it goes back to its owner; so a cluster that fell behind is given every map between, in order; once set it is never removed. Only the security administrator writes it. Empty, the default: one cluster.",
)
.dynamic();

/// `serverless.clusters.origins`: where each cluster's route nodes answer.
pub(crate) const ORIGINS: StrSetting = StrSetting::new(
    "serverless.clusters.origins",
    "",
    Scope::Node,
    "The origin of each serverless cluster behind one endpoint: <cluster id>=<http(s)://host:port>, separated by commas, at most 64. Every cluster the slot map names needs one.",
)
.dynamic();

/// `serverless.clusters.self`: this cluster's id, set once.
pub(crate) const SELF: StrSetting = StrSetting::new(
    "serverless.clusters.self",
    "",
    Scope::Node,
    "This serverless cluster's id among several behind one endpoint: 1 to 32 of a-z, 0-9 and -. Set once.",
)
.dynamic();

/// `serverless.clusters.retire_hold_seconds`: how long after a slot's
/// gained time the cluster that moved it away may retire its sealed copy.
pub(crate) const RETIRE_HOLD: IntSetting = IntSetting::new(
    "serverless.clusters.retire_hold_seconds",
    3_900,
    390,
    604_800,
    Scope::Node,
    "Seconds after a slot's gained time before the serverless cluster it moved away from may retire its sealed copy of an index in it: at least the gain pause and 10 s, and by default past the longest scroll or point-in-time keep-alive (1 h) and a margin, so views opened before the move end first.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[
    SLOTS.setting(),
    ORIGINS.setting(),
    SELF.setting(),
    RETIRE_HOLD.setting(),
];

/// Whether `key` is one of these settings.
pub(crate) fn names(key: &str) -> bool {
    [SLOTS_KEY, ORIGINS_KEY, SELF_KEY, MAP_MAX_AGE.key()].contains(&key)
}

/// Why `value` cannot be `key`'s value, for one of these settings.
pub(crate) fn refusal(key: &str, value: Option<&str>) -> Option<String> {
    let value = value?;
    let refused = match key {
        SLOTS_KEY => SlotMap::parse(value).err(),
        ORIGINS_KEY => Origins::parse(value).err(),
        SELF_KEY => oss_format::check_cluster_id(value).err(),
        _ => None,
    };
    // ALLOC: error path; the refusal's words.
    refused.map(|why| format!("[{key}]: {why}"))
}

/// Whether the register may go from `before` to `after`.
///
/// # Errors
///
/// The rule broken, in words.
pub(crate) fn judge(before: &ClusterSettings, after: &ClusterSettings) -> Result<(), String> {
    oss_format::judge_cluster_values(values(before), values(after))?;
    judge_bound(before, after)
}

/// Refuses any change to the map age bound while a slot moves (AC-47).
fn judge_bound(before: &ClusterSettings, after: &ClusterSettings) -> Result<(), String> {
    // A node whose reads fail keeps the bound it read, and a move waits the
    // bound it read before writing its epoch: a lower bound would end the
    // move's wait first, and a higher one read by a node that missed the
    // epoch would fence it only after the move stopped waiting.
    let bound = |settings: &ClusterSettings| {
        settings
            .value(MAP_MAX_AGE.key())
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or_else(|| i64::from(MAP_MAX_AGE.default()))
    };
    if bound(after) != bound(before) && (moving(before) || moving(after)) {
        // ALLOC: error path; one message.
        return Err(format!(
            "[{}] is not changed while a slot moves between serverless clusters",
            MAP_MAX_AGE.key()
        ));
    }
    Ok(())
}

/// Whether `settings`' slot map moves any slot.
fn moving(settings: &ClusterSettings) -> bool {
    let Some(map) = settings
        .value(SLOTS_KEY)
        .and_then(|v| SlotMap::parse(v).ok())
    else {
        return false;
    };
    (0..oss_format::SLOTS).any(|slot| map.place(slot).is_some_and(|at| at.target.is_some()))
}

fn values(settings: &ClusterSettings) -> ClusterValues<'_> {
    ClusterValues {
        this: settings.value(SELF_KEY),
        origins: settings.value(ORIGINS_KEY),
        slots: settings.value(SLOTS_KEY),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_are_checked_alone() {
        assert_eq!(refusal(SELF_KEY, Some("east-1")), None);
        assert!(refusal(SELF_KEY, Some("East")).unwrap().contains(SELF_KEY));
        assert!(refusal(SLOTS_KEY, Some("1;;0-5=a")).is_some());
        assert!(refusal(ORIGINS_KEY, Some("a=http://h")).is_some());
        assert_eq!(refusal(SLOTS_KEY, None), None);
        assert_eq!(refusal("other", Some("x")), None);
        assert!(names(SLOTS_KEY) && !names("serverless.clusters.other"));
        // The map's age bound is not changed while a slot moves.
        let held = |pairs: &[(&str, &str)]| {
            let mut settings = ClusterSettings::default();
            let changes: Vec<(&str, Option<&str>)> =
                pairs.iter().map(|(k, v)| (*k, Some(*v))).collect();
            settings.apply(&changes).expect("applied");
            settings
        };
        let bound = MAP_MAX_AGE.key();
        let moving = held(&[(SLOTS_KEY, "2;_;0-5=a>b;6-16383=a"), (bound, "60")]);
        let lower = held(&[(SLOTS_KEY, "2;_;0-5=a>b;6-16383=a"), (bound, "30")]);
        assert!(judge_bound(&moving, &lower).unwrap_err().contains(bound));
        assert!(judge_bound(&lower, &moving).is_err(), "raised");
        let still = held(&[(SLOTS_KEY, "2;_;0-16383=a"), (bound, "60")]);
        let lowered = held(&[(SLOTS_KEY, "2;_;0-16383=a"), (bound, "30")]);
        assert!(judge_bound(&still, &lowered).is_ok(), "nothing moves");
        // Only the security administrator moves tenants between clusters.
        assert!(crate::security_runtime::admin_only_setting(SLOTS_KEY));
        assert!(crate::security_runtime::admin_only_setting(SELF_KEY));
        assert!(crate::security_runtime::admin_only_setting(ORIGINS_KEY));
        // The registry names the keys the formats read.
        assert_eq!(
            [SLOTS.key(), ORIGINS.key(), SELF.key()],
            [SLOTS_KEY, ORIGINS_KEY, SELF_KEY]
        );
    }
}
