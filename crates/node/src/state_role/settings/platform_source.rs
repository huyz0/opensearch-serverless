//! The platform source of the wanted members, read from settings.

use std::time::Duration;

use oss_types::settings::{SettingError, Source};

use super::{
    MEMBER_SOURCE, PLATFORM_FIRST_ID, PLATFORM_PREFIX, PLATFORM_STABLE_MILLIS, PLATFORM_VOTERS,
};

// The platform source, when the settings choose it.
pub(super) fn platform(
    source: &dyn Source,
) -> Result<Option<crate::state_role::platform::Platform>, SettingError> {
    let bad = |key: &str, message: String| SettingError {
        key: key.to_owned(),
        message,
    };
    match MEMBER_SOURCE.get(source) {
        "register" => Ok(None),
        "platform" => {
            let prefix = PLATFORM_PREFIX.get(source);
            if prefix.is_empty() {
                return Err(bad(
                    PLATFORM_PREFIX.key(),
                    "is needed with serverless.state.membership.source=platform".to_owned(),
                ));
            }
            let stable = PLATFORM_STABLE_MILLIS.get(source)?;
            if u128::try_from(stable).unwrap_or(0) >= VIEW_MAX_AGE.as_millis() {
                return Err(bad(
                    PLATFORM_STABLE_MILLIS.key(),
                    "must be shorter than the 120 s a listing counts for".to_owned(),
                ));
            }
            let shared = crate::platform_view::shared();
            Ok(Some(crate::state_role::platform::Platform {
                voters: usize::try_from(PLATFORM_VOTERS.get(source)?).unwrap_or(3),
                prefix: prefix.to_owned(),
                first_id: u64::try_from(PLATFORM_FIRST_ID.get(source)?).unwrap_or(1),
                stable: Duration::from_millis(
                    u64::try_from(PLATFORM_STABLE_MILLIS.get(source)?).unwrap_or(60_000),
                ),
                view: std::sync::Arc::new(move || shared.names(VIEW_MAX_AGE)),
            }))
        }
        other => Err(bad(
            MEMBER_SOURCE.key(),
            format!("[{other}] is not register or platform"),
        )),
    }
}

/// How old a listing may be and still count.
const VIEW_MAX_AGE: Duration = Duration::from_secs(120);
