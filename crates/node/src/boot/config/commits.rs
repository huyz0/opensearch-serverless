//! The commit staging and logging variables.

/// The checkpoint age a node starts with.
const DEFAULT_CHECKPOINT_MILLIS: u64 = 60_000;

/// What a node does with staged commits besides staging them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Logged {
    /// Nothing.
    #[default]
    Off,
    /// Logs each in the node log (`OSS_COMMIT_LOGGED`).
    Write,
    /// Logs each, and opens a shard taken from a predecessor from the newest
    /// it logged (`OSS_COMMIT_OPEN_FROM_LOGGED`).
    Open,
}

impl Logged {
    /// Whether staged commits are logged.
    #[must_use]
    pub fn writes(self) -> bool {
        self != Self::Off
    }

    /// Whether a taken shard opens from a logged commit.
    #[must_use]
    pub fn opens(self) -> bool {
        self == Self::Open
    }
}

/// The checkpoint age a node with staged commits starts with, until the
/// cluster register names one (`serverless.wal.node_log.commits.checkpoint_millis`),
/// and what staged commits do besides. Staging, logging and opening from
/// logged commits are cluster settings read at start, answered under their old
/// variable names (`OSS_COMMIT_STAGING`, `OSS_COMMIT_LOGGED`,
/// `OSS_COMMIT_OPEN_FROM_LOGGED`; see `boot::persisted`). Logging needs
/// staging and opening needs logging: without the one it needs, each is off.
///
/// # Errors
///
/// A message naming a value that is not `true` or `false`.
pub(super) fn read(
    flag: &impl Fn(&str, &str) -> Result<bool, String>,
) -> Result<(Option<u64>, Logged), String> {
    let staging = flag("OSS_COMMIT_STAGING", "true")?.then_some(DEFAULT_CHECKPOINT_MILLIS);
    let logged = flag("OSS_COMMIT_LOGGED", "true")? && staging.is_some();
    let open = flag("OSS_COMMIT_OPEN_FROM_LOGGED", "true")? && logged;
    let mode = match (logged, open) {
        (false, _) => Logged::Off,
        (true, false) => Logged::Write,
        (true, true) => Logged::Open,
    };
    Ok((staging, mode))
}

#[cfg(test)]
#[path = "commit_tests.rs"]
mod tests;
