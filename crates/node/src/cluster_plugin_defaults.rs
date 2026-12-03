//! The defaults of the plugin cluster settings, as `GET /_cluster/settings`
//! with `include_defaults` shows them: the plugin's declared settings, each
//! with the value in force when nothing is set, and none the register holds.

use oss_coordinator::cluster::settings::Shown;

/// The prefix of the index state management settings.
const ISM: &str = "plugins.index_state_management.";

fn text(key: &str, value: &str) -> (String, Shown) {
    // ALLOC: one entry a default, once a read.
    (format!("{ISM}{key}"), Shown::Value(value.to_owned()))
}

fn list(key: &str, items: &[&str]) -> (String, Shown) {
    // ALLOC: as above.
    (
        format!("{ISM}{key}"),
        Shown::List(items.iter().map(|i| (*i).to_owned()).collect()),
    )
}

/// The plugin settings this node declares that are not in `held`, the keys
/// the register holds.
#[must_use]
pub fn ism_defaults(held: &[(String, Shown)]) -> Vec<(String, Shown)> {
    let all = [
        text("job_document_check.enabled", "true"),
        text("coordinator.backoff_millis", "50ms"),
        text("coordinator.sweep_period", "10m"),
        text("coordinator.sweep_skip_period", "5m"),
        text("coordinator.backoff_count", "2"),
        text("jitter", "0.6"),
        text(
            "restricted_index_pattern",
            "\\.opendistro_security|\\.kibana.*|\\.opendistro-ism-config",
        ),
        text("action_validation.enabled", "false"),
        list(
            "allow_list",
            &[
                "alias",
                "allocation",
                "close",
                "delete",
                "force_merge",
                "index_priority",
                "notification",
                "open",
                "publish_field_domains",
                "read_only",
                "read_write",
                "replica_count",
                "rollup",
                "rollover",
                "search_only",
                "shrink",
                "snapshot",
                "transform",
                "stop_replication",
                "convert_index_to_remote",
            ],
        ),
        text("allow_running_on_red_cluster", "false"),
        text("history.max_age", "24h"),
        text("history.number_of_shards", "1"),
        text("history.rollover_retention_period", "30d"),
        text("history.rollover_check_period", "8h"),
        text("history.max_docs", "2500000"),
        text("history.number_of_replicas", "1"),
        // Off here until the request cost of the history writes is measured.
        text("history.enabled", "false"),
        text("policy_version_reconciliation.enabled", "true"),
        text("job_interval", "5"),
        text("enabled", "true"),
        list("snapshot.deny_list", &[]),
    ];
    all.into_iter()
        .filter(|(key, _)| !held.iter().any(|(k, _)| k == key))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_the_register_holds_is_not_a_default() {
        let held = [(
            "plugins.index_state_management.job_interval".to_owned(),
            Shown::Value("1".to_owned()),
        )];
        let defaults = ism_defaults(&held);
        assert!(
            !defaults
                .iter()
                .any(|(k, _)| k == "plugins.index_state_management.job_interval")
        );
        assert!(
            defaults
                .iter()
                .any(|(k, _)| k == "plugins.index_state_management.enabled")
        );
        assert_eq!(ism_defaults(&[]).len(), defaults.len() + 1);
    }
}
