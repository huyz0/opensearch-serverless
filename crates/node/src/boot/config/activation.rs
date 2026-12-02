//! The shard activation settings read beside the rest of the configuration.

/// `serverless.activation.pinned_indexes`: the comma-separated names, trimmed,
/// empty ones dropped.
pub(super) fn pinned(value: &str) -> Vec<String> {
    value
        .split(',')
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect()
}
