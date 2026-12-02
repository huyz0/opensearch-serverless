//! Which membership provider the node runs and how often it asks it.

use std::time::Duration;

use oss_cluster::provider::{DEFAULT_PERIOD, MAX_PERIOD, MIN_PERIOD, PROVIDER_NAMES};

/// `serverless.membership.*`: where hints about the fleet come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// `serverless.membership.provider` (`OSS_MEMBERSHIP_PROVIDER`): one of
    /// the names the build knows; `s3-lease` by default, the leases alone.
    pub provider: String,
    /// `serverless.membership.poll_ms` (`OSS_MEMBERSHIP_POLL_MS`): how often a
    /// provider that has something to poll is asked, 1 to 30 seconds.
    pub poll: Duration,
}

/// Reads the provider's name and its period.
pub(super) fn read(
    or: &impl Fn(&str, &str) -> String,
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
) -> Result<Settings, String> {
    let provider = or("OSS_MEMBERSHIP_PROVIDER", PROVIDER_NAMES[0]);
    if !PROVIDER_NAMES.contains(&provider.as_str()) {
        return Err(format!(
            "OSS_MEMBERSHIP_PROVIDER [{provider}] is not one of {}",
            PROVIDER_NAMES.join(", ")
        ));
    }
    let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let poll = bounded(
        "OSS_MEMBERSHIP_POLL_MS",
        &millis(DEFAULT_PERIOD).to_string(),
        millis(MIN_PERIOD),
        millis(MAX_PERIOD),
    )?;
    Ok(Settings {
        provider,
        poll: Duration::from_millis(poll),
    })
}
