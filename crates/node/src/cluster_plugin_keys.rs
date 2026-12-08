//! The plugin cluster settings this node checks a value of before it stores
//! one: a value the plugin would refuse is refused here, as it would be there.

#![cfg(feature = "writer")]

/// The runner's interval setting, in minutes. Stored and echoed as the plugin
/// does; a managed index's next evaluation here is derived from its policy,
/// so the interval is not used to space runs.
pub const ISM_JOB_INTERVAL: &str = "plugins.index_state_management.job_interval";

/// The plugin's smallest interval, in minutes.
const ISM_JOB_INTERVAL_MIN: i64 = 1;

/// The refusal of `value` for the plugin setting `key`, in the plugin's words;
/// `None` for a value it accepts, a removal and a key not checked here.
#[must_use]
pub fn refusal(key: &str, value: Option<&str>) -> Option<String> {
    let value = value?;
    #[cfg(feature = "writer")]
    if key == oss_coordinator::auto_create::KEY {
        return oss_coordinator::auto_create::Policy::parse(value).err();
    }
    #[cfg(feature = "writer")]
    if key.starts_with(crate::security_runtime::SAML_PREFIX) {
        return crate::security_setting::saml::refusal(key, Some(value));
    }
    #[cfg(feature = "writer")]
    if key == crate::security_runtime::KERBEROS_PRINCIPALS
        || key == crate::security_runtime::KERBEROS_SKEW
    {
        return crate::security_kerberos::setting_refusal(key, value);
    }
    if key != ISM_JOB_INTERVAL {
        return None;
    }
    match value.trim().parse::<i64>() {
        Ok(n) if n >= ISM_JOB_INTERVAL_MIN => None,
        Ok(n) => Some(format!(
            "Failed to parse value [{n}] for setting [{key}] must be >= {ISM_JOB_INTERVAL_MIN}"
        )),
        Err(_) => Some(format!(
            "Failed to parse value [{value}] for setting [{key}]"
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_job_interval_is_a_whole_number_of_minutes_of_one_or_more() {
        for ok in ["1", "5", " 60 "] {
            assert_eq!(refusal(ISM_JOB_INTERVAL, Some(ok)), None, "{ok}");
        }
        assert_eq!(
            refusal(ISM_JOB_INTERVAL, Some("0")).as_deref(),
            Some(
                "Failed to parse value [0] for setting \
                 [plugins.index_state_management.job_interval] must be >= 1"
            )
        );
        assert!(refusal(ISM_JOB_INTERVAL, Some("-3")).is_some());
        assert!(refusal(ISM_JOB_INTERVAL, Some("soon")).is_some());
        assert!(refusal(ISM_JOB_INTERVAL, Some("1.5")).is_some());
    }

    #[test]
    fn a_removal_and_other_keys_are_not_judged() {
        assert_eq!(refusal(ISM_JOB_INTERVAL, None), None);
        assert_eq!(refusal("plugins.other.x", Some("-1")), None);
    }
}
