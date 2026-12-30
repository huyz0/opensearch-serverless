//! Reading the settings deciders take, with Java's messages for values
//! that do not parse.

use oss_stock_cluster_state::wire::settings::Settings;

use crate::error::AllocationError;

/// `Setting.intSetting(key, default, min)`.
pub(crate) fn int_at_least(
    settings: &Settings,
    key: &str,
    default: i32,
    min: i32,
) -> Result<i32, AllocationError> {
    let Some(value) = settings.get(key) else {
        return Ok(default);
    };
    let parsed: i32 = value.parse().map_err(|_| {
        AllocationError::setting(
            key,
            format!("Failed to parse value [{value}] for setting [{key}]"),
        )
    })?;
    if parsed < min {
        return Err(AllocationError::setting(
            key,
            format!("Failed to parse value [{value}] for setting [{key}] must be >= {min}"),
        ));
    }
    Ok(parsed)
}

/// An enum setting read as Java's `valueOf` of the upper-cased value.
pub(crate) fn upper<'v>(
    settings: &Settings,
    key: &str,
    default: &'v str,
    allowed: &[&'v str],
    illegal: &str,
) -> Result<Option<&'v str>, AllocationError> {
    let Some(value) = settings.get(key) else {
        return Ok(allowed.iter().copied().find(|a| *a == default));
    };
    let upper = value.to_uppercase();
    allowed
        .iter()
        .copied()
        .find(|a| *a == upper)
        .map(Some)
        .ok_or_else(|| AllocationError::setting(key, format!("Illegal {illegal} value [{upper}]")))
}

#[cfg(test)]
mod tests {
    use oss_stock_cluster_state::wire::settings::SettingValue;

    use super::*;

    fn one(key: &str, value: &str) -> Settings {
        let mut s = Settings::default();
        s.0.insert(key.into(), SettingValue::String(value.into()));
        s
    }

    #[test]
    fn ints_default_parse_and_hold_their_minimum() {
        assert_eq!(int_at_least(&Settings::default(), "k", -1, -1), Ok(-1));
        assert_eq!(int_at_least(&one("k", "4"), "k", -1, -1), Ok(4));
        assert!(int_at_least(&one("k", "x"), "k", -1, -1).is_err());
        assert!(int_at_least(&one("k", "-2"), "k", -1, -1).is_err());
    }

    #[test]
    fn enums_upper_case_and_refuse_strangers() {
        let allowed = ["ALL", "NONE"];
        assert_eq!(
            upper(&Settings::default(), "k", "ALL", &allowed, "x"),
            Ok(Some("ALL"))
        );
        assert_eq!(
            upper(&one("k", "none"), "k", "ALL", &allowed, "x"),
            Ok(Some("NONE"))
        );
        assert!(matches!(
            upper(&one("k", "some"), "k", "ALL", &allowed, "allocation.enable"),
            Err(AllocationError::Setting { message, .. }) if message == "Illegal allocation.enable value [SOME]"
        ));
    }
}
