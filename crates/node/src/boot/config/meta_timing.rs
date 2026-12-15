//! How often a node reads the cluster settings register and swaps a digest
//! with a peer.

/// The intervals of the two ways a node catches up on cluster state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetaTiming {
    /// `OSS_CLUSTER_SETTINGS_POLL_MS`: how often the cluster settings register
    /// is read, ms. A change hint makes the read sooner; this is the net.
    pub poll_millis: u64,
    /// `OSS_META_PROBE_MS`: how often the node swaps a digest of what it has
    /// applied with one random peer, ms. No store request.
    pub probe_millis: u64,
}

/// How often a cached index descriptor needs confirmation.
pub(super) fn confirm(or: &impl Fn(&str, &str) -> String) -> Result<u64, String> {
    or("OSS_INDEX_CONFIRM_MS", "5000")
        .parse()
        .map_err(|e| format!("OSS_INDEX_CONFIRM_MS: {e}"))
}

/// Reads both, each 1 ms to an hour.
pub(super) fn parse(
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
) -> Result<MetaTiming, String> {
    Ok(MetaTiming {
        poll_millis: bounded("OSS_CLUSTER_SETTINGS_POLL_MS", "10000", 1, 3_600_000)?,
        probe_millis: bounded("OSS_META_PROBE_MS", "5000", 1, 3_600_000)?,
    })
}
