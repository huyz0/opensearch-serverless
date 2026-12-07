//! The `OSS_INDEX_TEMPLATES` and `OSS_INGEST_PIPELINES` variables: whether a
//! node serves index templates and ingest pipelines.

use super::NodeConfig;

/// What a node serves of templates, pipelines and notification configs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AuthoringConfig {
    /// `serverless.index_templates.enabled`: serve the template routes and apply a template at create. On by default: it costs one marker GET on a create.
    pub index_templates: bool,
    /// `serverless.ingest.pipelines.enabled`: serve the pipeline routes and run the pipeline a write names. On by default: a write holds the run's two buffers of the request pool only from its first read of the pipelines, which a write that names none never makes.
    pub ingest_pipelines: bool,
    /// `OSS_BULK_STREAMING_ENABLED` enables full-duplex Streaming Bulk.
    pub bulk_streaming: bool,
    /// `serverless.search.pipelines.enabled`: serve the search pipeline routes and run the pipeline a search names. Off by default; read from the cluster register at start and followed live.
    pub search_pipelines: bool,
    /// `serverless.notifications.enabled`: serve the notifications config routes. On by default.
    pub notifications: bool,
}

/// Reads the switches with `flag`.
pub(in crate::boot) fn read(
    flag: &dyn Fn(&str, &str) -> Result<bool, String>,
) -> Result<AuthoringConfig, String> {
    Ok(AuthoringConfig {
        index_templates: flag("OSS_INDEX_TEMPLATES", "true")?,
        ingest_pipelines: flag("OSS_INGEST_PIPELINES", "true")?,
        bulk_streaming: flag("OSS_BULK_STREAMING_ENABLED", "false")?,
        search_pipelines: flag("OSS_SEARCH_PIPELINES", "false")?,
        notifications: flag("OSS_NOTIFICATIONS", "true")?,
    })
}

/// Gives the assembled node what this node's variables set.
pub(in crate::boot) fn apply(from: &NodeConfig, to: &mut crate::assemble::Config) {
    to.index_templates = from.authoring.index_templates;
    to.ingest_pipelines = from.authoring.ingest_pipelines;
    crate::plugin_gates::PluginGates::set(
        &to.live.search_pipelines,
        from.authoring.search_pipelines,
    );
    crate::plugin_gates::PluginGates::set(&to.live.notifications, from.authoring.notifications);
}

#[cfg(test)]
mod tests {
    use super::super::NodeConfig;
    use super::super::tests::{lookup, with};

    fn config(extra: &[(&str, &str)]) -> super::AuthoringConfig {
        NodeConfig::from_lookup(lookup(&with(extra)))
            .expect("valid")
            .authoring
    }

    #[test]
    fn templates_and_ingest_pipelines_are_on_and_each_stands_alone() {
        let defaults = config(&[]);
        assert!(defaults.index_templates && defaults.ingest_pipelines);
        let off = config(&[("OSS_INDEX_TEMPLATES", "false")]);
        assert!(!off.index_templates && off.ingest_pipelines);
        let pipelines = config(&[("OSS_INGEST_PIPELINES", "false")]);
        assert!(!pipelines.ingest_pipelines && pipelines.index_templates);
        let search = config(&[("OSS_SEARCH_PIPELINES", "true")]);
        assert!(search.search_pipelines && search.ingest_pipelines && !defaults.search_pipelines);
        for name in [
            "OSS_INDEX_TEMPLATES",
            "OSS_INGEST_PIPELINES",
            "OSS_SEARCH_PIPELINES",
        ] {
            assert!(NodeConfig::from_lookup(lookup(&with(&[(name, "yes")]))).is_err());
        }
    }

    #[test]
    fn bulk_streaming_is_an_explicit_transport_setting() {
        assert!(!config(&[]).bulk_streaming);
        assert!(config(&[("OSS_BULK_STREAMING_ENABLED", "true")]).bulk_streaming);
    }

    #[test]
    fn notifications_are_on_by_default_and_off_when_set_false() {
        assert!(config(&[]).notifications);
        assert!(!config(&[("OSS_NOTIFICATIONS", "false")]).notifications);
        assert!(NodeConfig::from_lookup(lookup(&with(&[("OSS_NOTIFICATIONS", "yes")]))).is_err());
    }
}
