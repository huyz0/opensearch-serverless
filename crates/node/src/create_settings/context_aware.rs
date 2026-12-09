//! The `index.context_aware.enabled` index setting.

/// `index.context_aware.enabled`: whether each segment of a shard holds one
/// partition, the value of the mapping's `context_aware_grouping` field
/// (final once the index exists; read when a shard opens).
pub(crate) const CONTEXT_AWARE: &str = "index.context_aware.enabled";

/// `index.context_aware.max_partitions`: the most distinct partitions a shard
/// takes between refreshes (a document of one more is refused, 429). Dynamic
/// as the other settings a shard reads from its descriptor are: an update is
/// stored at once and a shard takes it when it opens.
pub(crate) const MAX_PARTITIONS: &str = "index.context_aware.max_partitions";

/// Whether a create's checked settings turn the setting on.
pub(crate) fn context_aware_of(read: &[(String, String)]) -> bool {
    read.iter().any(|(k, v)| k == CONTEXT_AWARE && v == "true")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::create_settings::{checked, is_known, is_static};

    fn given(pairs: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Some((*v).to_owned())))
            .collect()
    }

    // docs/specs/context-aware-segments AC-1.
    #[test]
    fn the_setting_is_true_or_false_known_and_static() {
        for v in ["true", "false"] {
            let got = checked(&given(&[(CONTEXT_AWARE, v)]), 1, false, false);
            assert_eq!(got.expect("kept").len(), 1, "{v}");
        }
        assert!(checked(&given(&[(CONTEXT_AWARE, "yes")]), 1, false, false).is_err());
        assert!(is_known(CONTEXT_AWARE) && is_static(CONTEXT_AWARE));
        // Dynamic: an update is accepted and a shard reads it when it opens.
        assert!(is_known(MAX_PARTITIONS) && !is_static(MAX_PARTITIONS));
        for ok in ["1", "128"] {
            assert!(checked(&given(&[(MAX_PARTITIONS, ok)]), 1, false, false).is_ok());
        }
        for bad in ["0", "-1", "many"] {
            assert!(checked(&given(&[(MAX_PARTITIONS, bad)]), 1, false, false).is_err());
        }
        let kept = |v: &str| checked(&given(&[(CONTEXT_AWARE, v)]), 1, false, false).unwrap();
        assert!(context_aware_of(&kept("true")));
        assert!(!context_aware_of(&kept("false")));
        assert!(!context_aware_of(&[]));
    }
}
