//! How often the lease is renewed and the fleet's leases read.

use std::time::Duration;

/// `OSS_LEASE_TTL_MS`: how long a lease lives, 60 s unless set, at least 3
/// milliseconds.
pub(super) fn ttl_millis(get: &impl Fn(&str) -> Option<String>) -> Result<i64, String> {
    let text = get("OSS_LEASE_TTL_MS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "60000".to_owned());
    let ttl: i64 = text.parse().map_err(|e| format!("OSS_LEASE_TTL_MS: {e}"))?;
    if ttl < 3 {
        return Err(format!("OSS_LEASE_TTL_MS [{ttl}] is below 3"));
    }
    Ok(ttl)
}

/// `OSS_LEASE_REFRESH_MS`: how often the fleet's leases are read, when set and not 0.
pub(super) fn refresh_millis(get: &impl Fn(&str) -> Option<String>) -> Result<Option<u64>, String> {
    let Some(v) = get("OSS_LEASE_REFRESH_MS").filter(|v| !v.is_empty()) else {
        return Ok(None);
    };
    let millis: u64 = v
        .parse()
        .map_err(|e| format!("OSS_LEASE_REFRESH_MS: {e}"))?;
    // 0 is "as often as the lease is renewed".
    Ok((millis != 0).then_some(millis))
}

/// `OSS_DRAIN_SETTLE_MS`: two thirds of the lease lifetime unless set (0 is unset), up to 60,000.
pub(super) fn drain_settle(
    ttl_millis: i64,
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
) -> Result<u64, String> {
    let default = (ttl_millis.saturating_mul(2) / 3).clamp(1, 60_000);
    // 0 is the default.
    match bounded("OSS_DRAIN_SETTLE_MS", &default.to_string(), 0, 60_000)? {
        0 => Ok(u64::try_from(default).unwrap_or(1)),
        set => Ok(set),
    }
}

impl super::NodeConfig {
    /// How often the lease is renewed: a third of its lifetime.
    pub fn renew_every(&self) -> Duration {
        Duration::from_millis(u64::try_from(self.lease_ttl_millis / 3).unwrap_or(1).max(1))
    }

    /// How often the fleet's leases are read again: `OSS_LEASE_REFRESH_MS`,
    /// or as often as the lease is renewed.
    pub fn refresh_every(&self) -> Duration {
        self.lease_refresh_millis
            .map_or_else(|| self.renew_every(), Duration::from_millis)
    }
}

#[cfg(test)]
mod tests {
    use super::super::NodeConfig;
    use super::super::tests::{lookup, with};

    #[test]
    fn the_lease_refresh_interval_is_set_apart_from_the_renewal() {
        let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_LEASE_REFRESH_MS", "2000")])))
            .expect("valid");
        assert_eq!(c.refresh_every(), std::time::Duration::from_secs(2));
        assert_eq!(
            c.renew_every(),
            std::time::Duration::from_secs(20),
            "the renewal stays"
        );
    }

    #[test]
    fn a_lease_lifetime_set_is_used_as_set() {
        let c = NodeConfig::from_lookup(lookup(&with(&[("OSS_LEASE_TTL_MS", "30000")])))
            .expect("valid");
        assert_eq!(c.lease_ttl_millis, 30_000);
        assert_eq!(c.renew_every(), std::time::Duration::from_secs(10));
        assert_eq!(c.refresh_every(), c.renew_every());
    }
}
