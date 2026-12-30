//! The balanced allocator's settings, read from the round's cluster
//! settings as `BalancedShardsAllocator` holds them after the cluster
//! applied them.
//!
//! Ported from `BalancedShardsAllocator.java` at 3.10.0 (its `Setting`
//! constants and their validators) and `ShardMovementStrategy.java`. The
//! allocator timeout and the follow-up reroute priority are not read: a
//! round here runs to its end.

use oss_stock_cluster_state::wire::settings::Settings;

use crate::error::AllocationError;

const INDEX_BALANCE: &str = "cluster.routing.allocation.balance.index";
const SHARD_BALANCE: &str = "cluster.routing.allocation.balance.shard";
const MOVE_PRIMARY_FIRST: &str = "cluster.routing.allocation.move.primary_first";
const MOVEMENT_STRATEGY: &str = "cluster.routing.allocation.shard_movement_strategy";
const THRESHOLD: &str = "cluster.routing.allocation.balance.threshold";
const PRIMARY_CONSTRAINT_THRESHOLD: &str =
    "cluster.routing.allocation.primary_constraint.threshold";
const PREFER_PRIMARY: &str = "cluster.routing.allocation.balance.prefer_primary";
const PRIMARY_REBALANCE: &str = "cluster.routing.allocation.rebalance.primary.enable";
const IGNORE_THROTTLE_RESTORE: &str = "cluster.routing.allocation.remote_primary.ignore_throttle";
const PRIMARY_BUFFER: &str = "cluster.routing.allocation.rebalance.primary.buffer";

/// `ShardMovementStrategy`: which copies leave a node first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Movement {
    /// `NO_PREFERENCE`: nodes in a shuffled order, copies interleaved.
    NoPreference,
    /// `PRIMARY_FIRST`.
    PrimaryFirst,
    /// `REPLICA_FIRST`.
    ReplicaFirst,
}

/// What one round of the balanced allocator reads.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct BalancerSettings {
    pub index_balance: f32,
    pub shard_balance: f32,
    pub threshold: f32,
    pub primary_constraint_threshold: i64,
    pub prefer_primary_balance: bool,
    pub prefer_primary_rebalance: bool,
    pub ignore_throttle_in_restore: bool,
    pub primary_buffer: f32,
    pub movement: Movement,
}

impl BalancerSettings {
    /// The settings of `settings`, defaults for those it lacks.
    ///
    /// # Errors
    ///
    /// [`AllocationError::Setting`] for a value Java would refuse, in
    /// Java's words.
    pub(crate) fn read(settings: &Settings) -> Result<Self, AllocationError> {
        let index_balance = float(settings, INDEX_BALANCE, 0.55, 0.0)?;
        let shard_balance = float(settings, SHARD_BALANCE, 0.45, 0.0)?;
        let sum = index_balance + shard_balance;
        if sum <= 0.0 {
            return Err(AllocationError::setting(
                INDEX_BALANCE,
                format!(
                    "Balance factors [{INDEX_BALANCE}] and [{SHARD_BALANCE}] must sum to a value greater than zero but was [{}]",
                    java_float(sum)
                ),
            ));
        }
        let strategy = movement(settings)?;
        let movement = if strategy == Movement::NoPreference
            && boolean(settings, MOVE_PRIMARY_FIRST, false)?
        {
            Movement::PrimaryFirst
        } else {
            strategy
        };
        Ok(Self {
            index_balance,
            shard_balance,
            threshold: float(settings, THRESHOLD, 1.0, 0.0)?,
            primary_constraint_threshold: long_at_least(
                settings,
                PRIMARY_CONSTRAINT_THRESHOLD,
                10,
                0,
            )?,
            prefer_primary_balance: boolean(settings, PREFER_PRIMARY, false)?,
            prefer_primary_rebalance: boolean(settings, PRIMARY_REBALANCE, false)?,
            ignore_throttle_in_restore: boolean(settings, IGNORE_THROTTLE_RESTORE, true)?,
            primary_buffer: float(settings, PRIMARY_BUFFER, 0.10, 0.0)?,
            movement,
        })
    }
}

fn unparsable(key: &str, value: &str) -> AllocationError {
    AllocationError::setting(
        key,
        format!("Failed to parse value [{value}] for setting [{key}]"),
    )
}

/// `Setting.floatSetting(key, default, min)` (its maximum is
/// `Float.MAX_VALUE`); the minimums here are all zero.
fn float(settings: &Settings, key: &str, default: f32, min: f32) -> Result<f32, AllocationError> {
    let Some(value) = settings.get(key) else {
        return Ok(default);
    };
    let parsed = parse_float(value).ok_or_else(|| unparsable(key, value))?;
    if parsed < min {
        return Err(AllocationError::setting(
            key,
            format!(
                "Failed to parse value [{value}] for setting [{key}] must be >= {}",
                java_float(min)
            ),
        ));
    }
    if parsed > f32::MAX {
        return Err(AllocationError::setting(
            key,
            format!("Failed to parse value [{value}] for setting [{key}] must be <= 3.4028235E38"),
        ));
    }
    Ok(parsed)
}

/// `Float.parseFloat`: surrounding blanks, a sign, `NaN`, `Infinity`, a
/// decimal with an optional exponent and an optional type suffix.
/// Hexadecimal floats are refused.
pub(crate) fn parse_float(value: &str) -> Option<f32> {
    let trimmed = value.trim_matches(|c: char| c <= ' ');
    let (sign, body) = match trimmed.strip_prefix('-') {
        Some(rest) => (-1.0f32, rest),
        None => (1.0, trimmed.strip_prefix('+').unwrap_or(trimmed)),
    };
    match body {
        "NaN" => return Some(f32::NAN),
        "Infinity" => return Some(sign * f32::INFINITY),
        _ => {}
    }
    let digits = body.strip_suffix(['f', 'F', 'd', 'D']).unwrap_or(body);
    // Rust also reads `inf` and `nan`; a body of only digits, points,
    // exponents and signs leaves the rest to its parser, which refuses
    // an empty or digitless body as Java does.
    let plain = digits
        .chars()
        .all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '+' | '-'));
    if !plain || digits.starts_with(['e', 'E', '+', '-']) {
        return None;
    }
    digits.parse::<f32>().ok().map(|v| sign * v)
}

/// `Float.toString` for the values these messages print: whole numbers
/// and short fractions, always with a fraction part.
pub(crate) fn java_float(value: f32) -> String {
    let text = format!("{value}");
    if text.contains(['.', 'e', 'E', 'N', 'i']) {
        text
    } else {
        format!("{text}.0")
    }
}

/// `Setting.longSetting(key, default, min)`.
fn long_at_least(
    settings: &Settings,
    key: &str,
    default: i64,
    min: i64,
) -> Result<i64, AllocationError> {
    let Some(value) = settings.get(key) else {
        return Ok(default);
    };
    let parsed: i64 = value.parse().map_err(|_| unparsable(key, value))?;
    if parsed < min {
        return Err(AllocationError::setting(
            key,
            format!("Failed to parse value [{value}] for setting [{key}] must be >= {min}"),
        ));
    }
    Ok(parsed)
}

/// `Setting.boolSetting`: only `true` and `false`.
fn boolean(settings: &Settings, key: &str, default: bool) -> Result<bool, AllocationError> {
    match settings.get(key) {
        None => Ok(default),
        Some("true") => Ok(true),
        Some("false") => Ok(false),
        Some(other) => Err(AllocationError::setting(
            key,
            format!("Failed to parse value [{other}] as only [true] or [false] are allowed."),
        )),
    }
}

/// `ShardMovementStrategy.parse` of the upper-cased value.
fn movement(settings: &Settings) -> Result<Movement, AllocationError> {
    let Some(value) = settings.get(MOVEMENT_STRATEGY) else {
        return Ok(Movement::NoPreference);
    };
    match value.to_uppercase().as_str() {
        "NO_PREFERENCE" => Ok(Movement::NoPreference),
        "PRIMARY_FIRST" => Ok(Movement::PrimaryFirst),
        "REPLICA_FIRST" => Ok(Movement::ReplicaFirst),
        other => Err(AllocationError::setting(
            MOVEMENT_STRATEGY,
            format!("Illegal allocation.shard_movement_strategy value [{other}]"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use oss_stock_cluster_state::wire::settings::SettingValue;

    use super::*;

    fn with(pairs: &[(&str, &str)]) -> Settings {
        let mut s = Settings::default();
        for (k, v) in pairs {
            s.0.insert((*k).into(), SettingValue::String((*v).into()));
        }
        s
    }

    fn refused(pairs: &[(&str, &str)]) -> String {
        match BalancerSettings::read(&with(pairs)) {
            Err(AllocationError::Setting { message, .. }) => message,
            other => panic!("{pairs:?} read as {other:?}"),
        }
    }

    #[test]
    fn defaults_are_javas() {
        let s = BalancerSettings::read(&Settings::default()).unwrap();
        assert_eq!(
            (s.index_balance, s.shard_balance, s.threshold),
            (0.55, 0.45, 1.0)
        );
        assert_eq!(s.primary_constraint_threshold, 10);
        assert!(!s.prefer_primary_balance && !s.prefer_primary_rebalance);
        assert!(s.ignore_throttle_in_restore);
        assert_eq!(s.primary_buffer, 0.10);
        assert_eq!(s.movement, Movement::NoPreference);
    }

    #[test]
    fn strategies_and_the_deprecated_primary_first() {
        let read = |pairs: &[(&str, &str)]| BalancerSettings::read(&with(pairs)).unwrap().movement;
        assert_eq!(
            read(&[(MOVEMENT_STRATEGY, "Replica_First")]),
            Movement::ReplicaFirst
        );
        assert_eq!(
            read(&[(MOVEMENT_STRATEGY, "primary_first")]),
            Movement::PrimaryFirst
        );
        assert_eq!(
            read(&[(MOVE_PRIMARY_FIRST, "true")]),
            Movement::PrimaryFirst
        );
        // The deprecated switch only fills in for no preference.
        assert_eq!(
            read(&[
                (MOVE_PRIMARY_FIRST, "true"),
                (MOVEMENT_STRATEGY, "replica_first")
            ]),
            Movement::ReplicaFirst
        );
        assert_eq!(
            refused(&[(MOVEMENT_STRATEGY, "sideways")]),
            "Illegal allocation.shard_movement_strategy value [SIDEWAYS]"
        );
    }

    #[test]
    fn bad_values_are_refused_in_javas_words() {
        assert_eq!(
            refused(&[(THRESHOLD, "-1")]),
            format!("Failed to parse value [-1] for setting [{THRESHOLD}] must be >= 0.0")
        );
        assert_eq!(
            refused(&[(THRESHOLD, "1e39")]),
            format!(
                "Failed to parse value [1e39] for setting [{THRESHOLD}] must be <= 3.4028235E38"
            )
        );
        assert_eq!(
            refused(&[(THRESHOLD, "lots")]),
            format!("Failed to parse value [lots] for setting [{THRESHOLD}]")
        );
        assert_eq!(
            refused(&[(INDEX_BALANCE, "0"), (SHARD_BALANCE, "0")]),
            format!(
                "Balance factors [{INDEX_BALANCE}] and [{SHARD_BALANCE}] must sum to a value greater than zero but was [0.0]"
            )
        );
        assert_eq!(
            refused(&[(PRIMARY_CONSTRAINT_THRESHOLD, "-3")]),
            format!(
                "Failed to parse value [-3] for setting [{PRIMARY_CONSTRAINT_THRESHOLD}] must be >= 0"
            )
        );
        assert_eq!(
            refused(&[(PRIMARY_CONSTRAINT_THRESHOLD, "1.5")]),
            format!("Failed to parse value [1.5] for setting [{PRIMARY_CONSTRAINT_THRESHOLD}]")
        );
        assert_eq!(
            refused(&[(PREFER_PRIMARY, "yes")]),
            "Failed to parse value [yes] as only [true] or [false] are allowed."
        );
    }

    #[test]
    fn floats_parse_as_java_parses_them() {
        assert_eq!(parse_float(" 2.5f "), Some(2.5));
        assert_eq!(parse_float("+1e1"), Some(10.0));
        assert_eq!(parse_float("-0.5D"), Some(-0.5));
        assert_eq!(parse_float("Infinity"), Some(f32::INFINITY));
        assert_eq!(parse_float("-Infinity"), Some(f32::NEG_INFINITY));
        assert!(parse_float("NaN").is_some_and(f32::is_nan));
        for bad in ["", "e5", "inf", "nan", "1,5", "f", "--1", "+-1", "-+1"] {
            assert_eq!(parse_float(bad), None, "{bad}");
        }
        assert_eq!(java_float(0.0), "0.0");
        assert_eq!(java_float(1.5), "1.5");
        assert_eq!(java_float(f32::NAN), "NaN");
    }

    #[test]
    fn bounds_are_inclusive_and_one_factor_alone_balances() {
        let read = |pairs: &[(&str, &str)]| BalancerSettings::read(&with(pairs)).unwrap();
        let s = read(&[(INDEX_BALANCE, "1"), (SHARD_BALANCE, "0")]);
        assert_eq!((s.index_balance, s.shard_balance), (1.0, 0.0));
        let s = read(&[(INDEX_BALANCE, "0"), (SHARD_BALANCE, "1")]);
        assert_eq!((s.index_balance, s.shard_balance), (0.0, 1.0));
        assert_eq!(read(&[(THRESHOLD, "3.4028235E38")]).threshold, f32::MAX);
        assert_eq!(
            read(&[(PRIMARY_CONSTRAINT_THRESHOLD, "0")]).primary_constraint_threshold,
            0
        );
        // Rust reads "inf" and "nan"; Java's parseFloat does not.
        assert_eq!(parse_float("inf"), None);
        assert_eq!(parse_float("nan"), None);
        for digitless in ["", ".", ".e", "f"] {
            assert_eq!(parse_float(digitless), None, "{digitless}");
        }
    }
}
