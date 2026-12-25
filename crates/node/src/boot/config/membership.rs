//! Which membership provider the node runs and how often it asks it.

use std::time::Duration;

use oss_cluster::provider::{DEFAULT_PERIOD, MAX_PERIOD, MIN_PERIOD, PROVIDER_NAMES};

/// `serverless.membership.*`: where hints about the fleet come from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    /// `serverless.membership.provider` (a cluster setting; `OSS_MEMBERSHIP_PROVIDER`
    /// is read only where no register is, as in these tests): one of the names
    /// the build knows; `s3-lease` by default, the leases alone.
    pub provider: String,
    /// `serverless.membership.poll_ms` (`OSS_MEMBERSHIP_POLL_MS`): how often a
    /// provider that has something to poll is asked, 1 to 30 seconds.
    pub poll: Duration,
    /// The Kubernetes provider's settings, read when it is the provider.
    pub kubernetes: Option<Kubernetes>,
    /// `discovery.seed_hosts` (`OSS_DISCOVERY_SEED_HOSTS`), a bootstrap value:
    /// the addresses a node with the `seeds` provider asks for its first
    /// fleet view, as `host:port`. Read only with `seeds`; empty otherwise.
    pub seeds: Vec<String>,
}

#[path = "membership_seeds.rs"]
pub(crate) mod seeds;

/// The prefix that names a membership plugin: `plugin:<id>`.
pub const PLUGIN: &str = "plugin:";

/// Whether `id` has the plugin system's form, `[a-z][a-z0-9_-]{1,40}`.
fn plugin_id(id: &str) -> bool {
    let mut chars = id.chars();
    (2..=41).contains(&id.len())
        && chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// The name that selects the Kubernetes provider.
pub const KUBERNETES: &str = "kubernetes";

/// `OSS_MEMBERSHIP_K8S_*`: which service lists the fleet and how to reach the API.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Kubernetes {
    /// `_SERVICE`: the headless service.
    pub service: String,
    /// `_NAMESPACE`; none reads the service account's namespace file.
    pub namespace: Option<String>,
    /// `_API`: the API server's base URL.
    pub api: String,
    /// `_TOKEN_FILE`.
    pub token_file: String,
    /// `_CA_FILE`.
    pub ca_file: String,
    /// `_PORT_NAME`: the transport port's name in a slice.
    pub port_name: String,
    /// `_POD_NAME_IS_NODE_ID`: the deployer sets `node.name` from the pod name.
    pub pod_is_node_id: bool,
    /// More labels the endpoint slices must carry (`app=state`), comma separated.
    pub label_selector: Option<String>,
}

/// Reads the provider's name and its period.
pub(super) fn read(
    or: &impl Fn(&str, &str) -> String,
    flag: &impl Fn(&str, &str) -> Result<bool, String>,
    bounded: &impl Fn(&str, &str, u64, u64) -> Result<u64, String>,
) -> Result<Settings, String> {
    let provider = or("OSS_MEMBERSHIP_PROVIDER", PROVIDER_NAMES[0]);
    if let Some(id) = provider.strip_prefix(PLUGIN) {
        if !plugin_id(id) {
            return Err(format!(
                "OSS_MEMBERSHIP_PROVIDER [{provider}]: a plugin id is [a-z][a-z0-9_-]{{1,40}}"
            ));
        }
    } else if provider != KUBERNETES && !PROVIDER_NAMES.contains(&provider.as_str()) {
        return Err(format!(
            "OSS_MEMBERSHIP_PROVIDER [{provider}] is not one of {}, {KUBERNETES}, {PLUGIN}<id>",
            PROVIDER_NAMES.join(", ")
        ));
    }
    let kubernetes = if provider == KUBERNETES {
        let service = or("OSS_MEMBERSHIP_K8S_SERVICE", "");
        if service.is_empty() {
            return Err(
                "serverless.membership.kubernetes.service is required with the kubernetes provider (OSS_MEMBERSHIP_K8S_SERVICE)".to_owned(),
            );
        }
        let mount = "/var/run/secrets/kubernetes.io/serviceaccount";
        let namespace = or("OSS_MEMBERSHIP_K8S_NAMESPACE", "");
        Some(Kubernetes {
            service,
            namespace: (!namespace.is_empty()).then_some(namespace),
            api: or("OSS_MEMBERSHIP_K8S_API", "https://kubernetes.default.svc"),
            token_file: or("OSS_MEMBERSHIP_K8S_TOKEN_FILE", &format!("{mount}/token")),
            ca_file: or("OSS_MEMBERSHIP_K8S_CA_FILE", &format!("{mount}/ca.crt")),
            port_name: or("OSS_MEMBERSHIP_K8S_PORT_NAME", "transport"),
            pod_is_node_id: flag("OSS_MEMBERSHIP_K8S_POD_NAME_IS_NODE_ID", "false")?,
            label_selector: Some(or("OSS_MEMBERSHIP_K8S_LABEL_SELECTOR", ""))
                .filter(|s| !s.is_empty()),
        })
    } else {
        None
    };
    let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
    let poll = bounded(
        "OSS_MEMBERSHIP_POLL_MS",
        &millis(DEFAULT_PERIOD).to_string(),
        millis(MIN_PERIOD),
        millis(MAX_PERIOD),
    )?;
    let seeds = if provider == oss_cluster::provider::SEEDS {
        seeds::parse(&or("OSS_DISCOVERY_SEED_HOSTS", ""))
            .map_err(|e| format!("OSS_DISCOVERY_SEED_HOSTS: {e}"))?
    } else {
        Vec::new()
    };
    Ok(Settings {
        provider,
        poll: Duration::from_millis(poll),
        kubernetes,
        seeds,
    })
}
