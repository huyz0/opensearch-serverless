//! The tenant-level variables: `OSS_TENANT_LEVELS` and `OSS_TENANT_DEFAULT_TIER`.

/// `OSS_TENANT_LEVELS` (off, observe or enforce) and `OSS_TENANT_DEFAULT_TIER` (none, small,
/// standard or large).
///
/// # Errors
///
/// A value outside its choices.
pub(super) fn read(
    or: &impl Fn(&str, &str) -> String,
) -> Result<(&'static str, &'static str), String> {
    let levels = match or("OSS_TENANT_LEVELS", "observe").as_str() {
        "off" => "off",
        "observe" => "observe",
        "enforce" => "enforce",
        other => {
            return Err(format!(
                "OSS_TENANT_LEVELS is [{other}], not off, observe or enforce"
            ));
        }
    };
    let tier = match or("OSS_TENANT_DEFAULT_TIER", "").as_str() {
        "" => "",
        "small" => "small",
        "standard" => "standard",
        "large" => "large",
        other => {
            return Err(format!(
                "OSS_TENANT_DEFAULT_TIER is [{other}], not small, standard or large"
            ));
        }
    };
    Ok((levels, tier))
}
