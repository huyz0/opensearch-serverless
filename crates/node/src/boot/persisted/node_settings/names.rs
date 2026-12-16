//! The environment name each node-local boot value is read under, and the setting key that sets it.

/// Each row of `names.tsv`: the environment name and the setting key.
#[must_use]
pub fn table() -> &'static [(&'static str, &'static str)] {
    static ROWS: std::sync::OnceLock<Vec<(&'static str, &'static str)>> =
        std::sync::OnceLock::new();
    ROWS.get_or_init(|| {
        // ALLOC: one entry a row, once.
        include_str!("names.tsv")
            .lines()
            .filter(|line| !line.starts_with('#') && !line.trim().is_empty())
            .filter_map(|line| line.split_once('\t'))
            .collect()
    })
}

/// The setting key for an environment name.
#[must_use]
pub fn key_of(name: &str) -> Option<&'static str> {
    table().iter().find(|row| row.0 == name).map(|row| row.1)
}

/// The environment name a setting key answers.
#[must_use]
pub fn name_of(key: &str) -> Option<&'static str> {
    table().iter().find(|row| row.1 == key).map(|row| row.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table_maps_both_ways_and_has_no_repeat() {
        let rows = table();
        assert!(rows.len() > 100, "{}", rows.len());
        let mut keys: Vec<_> = rows.iter().map(|r| r.1).collect();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), rows.len());
        for &(name, key) in rows {
            assert_eq!(key_of(name), Some(key));
            assert_eq!(name_of(key), Some(name));
            assert!(name.starts_with("OSS_"), "{name}");
        }
    }

    #[test]
    fn stock_names_and_the_membership_family_are_in_it() {
        assert_eq!(key_of("OSS_NODE_ID"), Some("node.name"));
        assert_eq!(key_of("OSS_CLUSTER"), Some("cluster.name"));
        assert_eq!(
            key_of("OSS_MEMBERSHIP_K8S_TOKEN_FILE"),
            Some("serverless.membership.k8s.token_file")
        );
        assert_eq!(key_of("OSS_FS_ROOT"), Some("serverless.node.fs_root"));
        assert_eq!(key_of("OSS_AD"), None);
    }
}
