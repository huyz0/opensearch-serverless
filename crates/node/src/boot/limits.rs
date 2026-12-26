//! The fixed bounds of a booted node's replay, incarnation and transport
//! authentication checks.

use std::time::Duration;

/// The buffer a descriptor, a head or a lease is read through.
pub(crate) const READ_BUFFER: usize = 1 << 20;

/// The bytes a takeover's replay buffers before it commits locally.
pub(crate) const REPLAY_BUFFER: usize = 16_777_216;

/// How long a held shard's index incarnation is trusted before it is read again.
pub(crate) const INCARNATION_WINDOW: Duration = Duration::from_secs(600);

/// The transport authentication window for a lease of `lease_ttl_millis`:
/// how far a request's signed time may be from when a worker takes it, and
/// how long its nonce is remembered. At least the copy confirm deadline cap,
/// so a copy ask waiting in a holder's queue within its own deadline is not
/// refused as too old under a short lease.
pub(crate) fn auth_window_millis(lease_ttl_millis: i64) -> i64 {
    lease_ttl_millis.max(crate::copies_setting::MAX_CONFIRM_TIMEOUT_MILLIS)
}

#[cfg(test)]
mod tests {
    use super::auth_window_millis;
    use crate::copies_setting::MAX_CONFIRM_TIMEOUT_MILLIS;

    // docs/specs/ebs-recopy-time: a short lease does not shorten the window
    // below the longest a copy ask may wait.
    #[test]
    fn the_auth_window_is_the_lease_but_never_below_the_confirm_cap() {
        assert_eq!(auth_window_millis(3_000), MAX_CONFIRM_TIMEOUT_MILLIS);
        assert_eq!(auth_window_millis(60_000), 60_000);
        assert_eq!(auth_window_millis(90_000), 90_000);
    }
}
