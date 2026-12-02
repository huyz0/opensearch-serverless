//! The commit staging and logging variables.

/// The checkpoint age a node starts with.
const DEFAULT_CHECKPOINT_MILLIS: u64 = 60_000;

/// The variable that named the checkpoint age before the cluster register
/// did; a node no longer reads it.
pub(super) const MOVED_CHECKPOINT: &str = "OSS_COMMIT_CHECKPOINT_MS";

/// The warning for a variable a node no longer reads, when it is set.
pub(super) fn moved(get: &impl Fn(&str) -> Option<String>) -> Option<String> {
    get(MOVED_CHECKPOINT).filter(|v| !v.is_empty()).map(|_| {
        // ALLOC: one message, once at start.
        format!(
            "{MOVED_CHECKPOINT} is ignored: the checkpoint age is the cluster setting \
             serverless.wal.node_log.commits.checkpoint_millis (PUT /_cluster/settings)"
        )
    })
}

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

/// The checkpoint age a node with staged commits (`OSS_COMMIT_STAGING`)
/// starts with, until the cluster register names one
/// (`serverless.wal.node_log.commits.checkpoint_millis`); whether staged
/// commits are logged
/// (`OSS_COMMIT_LOGGED`, which needs staging), and whether a taken shard
/// opens from one (`OSS_COMMIT_OPEN_FROM_LOGGED`, which needs logging).
///
/// # Errors
///
/// A message naming a variable out of bounds, or logging without staging.
pub(super) fn read(
    flag: &impl Fn(&str, &str) -> Result<bool, String>,
) -> Result<(Option<u64>, Logged), String> {
    let checkpoint = DEFAULT_CHECKPOINT_MILLIS;
    let staging = flag("OSS_COMMIT_STAGING", "true")?.then_some(checkpoint);
    let logged = flag("OSS_COMMIT_LOGGED", "true")?;
    if logged && staging.is_none() {
        return Err("OSS_COMMIT_LOGGED needs OSS_COMMIT_STAGING".to_owned());
    }
    let open = flag("OSS_COMMIT_OPEN_FROM_LOGGED", "true")?;
    if open && !logged {
        return Err("OSS_COMMIT_OPEN_FROM_LOGGED needs OSS_COMMIT_LOGGED".to_owned());
    }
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
