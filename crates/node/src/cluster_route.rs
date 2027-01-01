//! `GET` and `PUT /_cluster/settings`: the cluster config register at the
//! surface a caller reaches.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/rest/ClusterSettingsHandler.java`.
//! What a body may say and the words of each refusal are
//! `oss_coordinator::cluster::settings`'s; this reads the register and writes
//! it.

mod describe;
mod ebs_checks;
#[path = "query_settings.rs"]
mod query_settings;
mod registry_check;

use std::io::Write;
use std::sync::Arc;

use oss_blob::BlobStore;
use oss_coordinator::cluster::settings::{
    Setting, Shown, ack_body, parse_update_noted, settings_body_with,
};
use oss_format::{ClusterSettings, MAX_CLUSTER_SETTINGS_BYTES, Setting as Held};
use oss_meta::{ClusterConfig, MetaError};
use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};
use oss_types::settings::Registry;

use crate::route_util::{flag, refuse, refused};
use ebs_checks::{check_ebs_shape, ebs_off_refusal, ebs_switch_refusal, names_ebs_shape};
use registry_check::registry_check;

/// The buffer a request reads and writes the register through: written, a
/// control character takes six bytes.
const REGISTER_BUFFER: usize = 6 * MAX_CLUSTER_SETTINGS_BYTES;

/// The most bytes an update body may be.
const MAX_BODY: usize = 1 << 20;

/// What a settings read takes.
const READ_PARAMS: &[&str] = &[
    "include_defaults",
    "flat_settings",
    "master_timeout",
    "cluster_manager_timeout",
    "timeout",
];

/// Serves the cluster settings routes over the cluster config register.
pub struct ClusterService {
    config: ClusterConfig,
    commit_period_millis: u64,
    remotes: Option<crate::remote_roots::RemoteRoots>,
    registry: Option<Registry>,
    plugin_settings: Option<std::sync::Arc<crate::plugin_gates::settings::PluginSettings>>,
    gates: Option<crate::plugin_gates::PluginGates>,
    fleet: Option<std::sync::Arc<crate::writer::LiveLeases>>,
    ebs_only: bool,
    security_admin: std::sync::OnceLock<AdminGate>,
    admin_check: std::sync::OnceLock<MergedCheck>,
}

/// A check of the whole register an update would leave, for the settings only the
/// administrator writes: why it is refused, if it is.
pub type MergedCheck = Box<dyn Fn(&ClusterSettings) -> Result<(), String> + Send + Sync>;

/// The security plugin's refusal of a caller who is not its administrator: a status and a body.
pub type AdminGate =
    Box<dyn Fn(&Request<'_>) -> Result<Option<(u16, String)>, RestError> + Send + Sync>;

/// The settings only the security administrator may write: the SAML domain's, which name the
/// identity provider every node trusts (docs/adr/0146).
fn admin_only_key(key: &str) -> bool {
    crate::security_runtime::admin_only_setting(key)
}

/// The settings only the security administrator may read: the administrator-only settings
/// less the repository roots and the stock cluster a route node serves beside, which are
/// not secrets.
fn hidden_key(key: &str) -> bool {
    admin_only_key(key)
        && !crate::settings::snapshots::ROOT_KEYS.contains(&key)
        && !crate::security_runtime::SERVED_BESIDE.contains(&key)
}

/// Whether `key` is an awareness setting EBS copies read: the attributes,
/// or an attribute's forced values.
fn is_awareness(key: &str) -> bool {
    key == oss_cluster::zones::AWARENESS_ATTRIBUTES
        || key
            .strip_prefix("cluster.routing.allocation.awareness.force.")
            .is_some_and(|rest| rest.ends_with(".values"))
}

fn shown(settings: &ClusterSettings) -> Vec<(String, Shown)> {
    // ALLOC: one entry a setting, bounded by the register's size limit.
    settings
        .settings()
        .iter()
        .filter(|(key, _)| !crate::settings::formed::reserved(key))
        .map(|(key, value)| {
            let value = match value {
                Held::Value(v) => Shown::Value(v.clone()),
                Held::List(items) => Shown::List(items.clone()),
            };
            (key.clone(), value)
        })
        .collect()
}

fn failed(e: &MetaError) -> RestError {
    match e {
        MetaError::SettingsRefused(_) => {
            // ALLOC: error path; the refusal's words.
            refuse(400, "illegal_argument_exception", e.to_string())
        }
        MetaError::Contended => refuse(
            503,
            "cluster_config_contended",
            "the cluster settings moved under every attempt to write them; retry",
        ),
        // ALLOC: error path; the failure's words.
        _ => refuse(500, "cluster_config_failure", e.to_string()),
    }
}

impl ClusterService {
    /// A service over the register under `base` of `store`, `commit_period_millis`
    /// being the node's commit period, which bounds a checkpoint age.
    ///
    /// # Errors
    ///
    /// [`MetaError::Format`] for a base that is not empty and does not end in
    /// `/`.
    pub fn new(
        registers: &crate::meta_registers::MetaRegisters,
        store: Arc<dyn BlobStore>,
        base: &str,
        commit_period_millis: u64,
    ) -> Result<Self, MetaError> {
        Ok(Self {
            config: registers.cluster_config(store, base)?,
            commit_period_millis,
            remotes: None,
            registry: None,
            plugin_settings: None,
            gates: None,
            fleet: None,
            ebs_only: false,
            security_admin: std::sync::OnceLock::new(),
            admin_check: std::sync::OnceLock::new(),
        })
    }

    /// Refuses an update naming a setting only the security administrator may write when
    /// `gate` refuses its caller. The first gate set stays.
    pub fn with_security_admin(&self, gate: AdminGate, check: MergedCheck) {
        let _ = self.security_admin.set(gate);
        let _ = self.admin_check.set(check);
    }

    /// Applies each update it writes to `gates` at once, not at the node's
    /// next read of the register.
    #[must_use]
    pub fn with_gates(mut self, gates: crate::plugin_gates::PluginGates) -> Self {
        self.gates = Some(gates);
        self
    }

    /// Checks each update against `registry`: a bad value of a setting it
    /// defines is refused, and a key it does not define is accepted with a
    /// warning. Without it every key is accepted silently.
    #[must_use]
    pub fn with_registry(mut self, registry: Registry) -> Self {
        self.registry = Some(registry);
        self
    }

    /// Also checks the keys the loaded plugins declare, as it checks the
    /// registry's.
    #[must_use]
    pub fn with_plugin_settings(
        mut self,
        settings: std::sync::Arc<crate::plugin_gates::settings::PluginSettings>,
    ) -> Self {
        self.plugin_settings = Some(settings);
        self
    }

    /// Refuses turning `serverless.storage.ebs.enabled` on while a member
    /// `fleet` last saw does not serve `ebs` indices.
    #[must_use]
    pub fn with_fleet(mut self, fleet: Option<std::sync::Arc<crate::writer::LiveLeases>>) -> Self {
        self.fleet = fleet;
        self
    }

    /// Refuses turning `serverless.storage.ebs.enabled` off when `on`: the
    /// cluster keeps every index on node disks.
    #[must_use]
    pub fn with_ebs_only(mut self, on: bool) -> Self {
        self.ebs_only = on;
        self
    }

    /// Checks the replication remotes an update names against `remotes`.
    /// Without it a service refuses every remote: nothing is readable until an operator names a root.
    #[must_use]
    pub fn with_remotes(mut self, remotes: crate::remote_roots::RemoteRoots) -> Self {
        self.remotes = Some(remotes);
        self
    }

    fn buffer(req: &mut Request<'_>) -> Result<Vec<u8>, RestError> {
        req.body().reserve(REGISTER_BUFFER)?;
        // ALLOC: one buffer a request, REGISTER_BUFFER, reserved above.
        Ok(vec![0u8; REGISTER_BUFFER])
    }

    /// Persists `changes` to the register and puts them in force on this
    /// node, as an update of `PUT /_cluster/settings` does for settings the
    /// caller has already judged (a route that writes its own switches).
    ///
    /// # Errors
    ///
    /// The register's refusal or failure.
    pub fn set(
        &self,
        req: &mut Request<'_>,
        changes: &[(&str, Option<&str>)],
    ) -> Result<(), RestError> {
        let mut buf = Self::buffer(req)?;
        let sent = std::time::Instant::now();
        let written = self
            .config
            .update(changes, &mut buf)
            .map_err(|e| failed(&e))?;
        if let Some(gates) = &self.gates {
            gates.written(&written, sent);
        }
        Ok(())
    }

    /// `GET /_cluster/settings`.
    pub fn read(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let flat = flag(req, "flat_settings", false);
        let defaults = flag(req, "include_defaults", false);
        let mut buf = Self::buffer(req)?;
        let value = self.config.read(&mut buf).map_err(|e| failed(&e))?;
        let mut held = shown(&value.settings);
        // A caller who is not the security administrator is not shown the settings that name
        // the node's identity providers and sinks.
        if let Some(gate) = self.security_admin.get()
            && held.iter().any(|(key, _)| hidden_key(key))
            && gate(req)?.is_some()
        {
            held.retain(|(key, _)| !hidden_key(key));
        }
        // A node with the plugin gates also declares the plugin's settings.
        let shown_defaults = if defaults {
            let plugin = if self.gates.is_some() {
                crate::cluster_plugin_defaults::ism_defaults(&held)
            } else {
                Vec::new()
            };
            let all = self.defaults(&held, plugin);
            req.body().reserve(all.len().saturating_mul(160))?;
            Some(all)
        } else {
            None
        };
        let body = settings_body_with(&held, flat, shown_defaults.as_deref());
        resp.send(200, JSON, body.as_bytes())
    }

    /// The request's body, whole, charged to the request-body pool.
    fn body(req: &mut Request<'_>) -> Result<Vec<u8>, RestError> {
        let declared = req
            .body()
            .declared_length()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        if declared > MAX_BODY {
            return Err(RestError::too_large());
        }
        req.body().reserve(declared)?;
        // ALLOC: the body, at most MAX_BODY, reserved above.
        let mut body = Vec::with_capacity(declared);
        while let Some(chunk) = req.body().next_chunk()? {
            if body.len().saturating_add(chunk.len()) > MAX_BODY {
                return Err(RestError::too_large());
            }
            body.extend_from_slice(chunk);
        }
        Ok(body)
    }

    /// `PUT /_cluster/settings`.
    pub fn update(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let flat = flag(req, "flat_settings", false);
        let body = Self::body(req)?;
        self.update_with(&body, flat, req, resp)
    }

    /// `PUT /_plugins/_query/settings`: the SQL and PPL switches, written as the
    /// cluster settings they are.
    pub fn update_query(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let body = query_settings::translate_write(&Self::body(req)?)?;
        self.update_with(&body, false, req, resp)
    }

    fn update_with(
        &self,
        body: &[u8],
        flat: bool,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let none = crate::remote_roots::RemoteRoots::default();
        let remotes = self.remotes.as_ref().unwrap_or(&none);
        let (settings, mut warnings): (Vec<Setting>, Vec<String>) = parse_update_noted(
            Some(body),
            self.commit_period_millis,
            // Only the replication remotes are checked here.
            &|flat: &[Setting]| remotes.check(flat),
        )
        .map_err(refused)?;
        if let Some((key, _)) = settings
            .iter()
            .find(|(key, _)| crate::settings::formed::reserved(key))
        {
            return Err(refuse(
                400,
                "illegal_argument_exception",
                // ALLOC: error path; the refusal's words.
                format!("[{key}] records where the cluster keeps its metadata: no update sets it"),
            ));
        }
        if let Some(gate) = self.security_admin.get()
            && settings.iter().any(|(key, _)| admin_only_key(key))
            && let Some((status, body)) = gate(req)?
        {
            return resp.send(status, JSON, body.as_bytes());
        }
        if let Some(registry) = &self.registry {
            registry_check(
                registry,
                self.plugin_settings.as_deref(),
                &settings,
                &mut warnings,
            )?;
        }
        if let Some(why) = self
            .fleet
            .as_ref()
            .and_then(|f| ebs_switch_refusal(&settings, f))
            .or_else(|| self.ebs_only.then(|| ebs_off_refusal(&settings)).flatten())
        {
            return Err(refuse(400, "illegal_argument_exception", why));
        }
        // ALLOC: one pair of references a setting, bounded by the body.
        let changes: Vec<(&str, Option<&str>)> = settings
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_deref()))
            .collect();
        let mut buf = Self::buffer(req)?;
        // An update that names a commit switch is judged as it leaves the
        // register, in the attempt that writes it; one that names none is
        // not refused for a combination already held.
        let names_switch = changes
            .iter()
            .any(|(key, _)| oss_writer::publish::staging::is_switch(key));
        let names_mark = changes
            .iter()
            .any(|(key, _)| crate::disk_class::names_mark(key));
        let names_shape = changes.iter().any(|(key, _)| names_ebs_shape(key));
        let admin_check = self
            .admin_check
            .get()
            .filter(|_| changes.iter().any(|(key, _)| admin_only_key(key)));
        let names_clusters = changes
            .iter()
            .any(|(key, _)| crate::settings::clusters::names(key));
        let check = |merged: &oss_format::ClusterSettings| -> Result<(), String> {
            if let Some(check) = admin_check {
                check(merged)?;
            }
            if names_switch {
                oss_writer::publish::staging::check_switches(merged)?;
            }
            if names_mark {
                crate::disk_class::check(merged)?;
            }
            if names_shape {
                check_ebs_shape(merged)?;
            }
            Ok(())
        };
        // An update naming the cluster map is judged against the value it
        // replaces, read in the same attempt.
        let sent = std::time::Instant::now();
        let written = if names_clusters {
            self.config
                .update_judged(&changes, &mut buf, &|before, after| {
                    crate::settings::clusters::judge(before, after)?;
                    check(after)
                })
        } else {
            self.config.update_checked(&changes, &mut buf, &check)
        }
        .map_err(|e| failed(&e))?;
        if let Some(gates) = &self.gates {
            gates.written(&written, sent);
        }
        let body = ack_body(&shown(&written), flat);
        if warnings.is_empty() {
            return resp.send(200, JSON, body.as_bytes());
        }
        // ALLOC: one header value, bounded by the body's keys.
        let warning = warnings
            .iter()
            .map(|w| format!("299 - \"{}\"", w.replace('"', "'")))
            .collect::<Vec<_>>()
            .join(", ");
        let len = u64::try_from(body.len()).unwrap_or(u64::MAX);
        let mut out = resp.start(
            200,
            Some(JSON),
            Length::Known(len),
            &[("warning", &warning)],
        )?;
        out.write_all(body.as_bytes())?;
        out.finish()
    }
}

/// The routes of cluster settings and remote transport information.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<ClusterService>) -> Result<Router, RouteError> {
    let read = Arc::clone(&service);
    router
        .route(
            Method::Get,
            "/_remote/info",
            &[],
            |_: &mut Request<'_>, response: &mut Response<'_>| {
                // Replication reads remote object stores without a cluster transport connection.
                response.send(200, JSON, b"{}")
            },
        )?
        .route(
            Method::Get,
            "/_cluster/settings",
            READ_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| read.read(req, resp),
        )?
        .route(
            Method::Get,
            "/_cluster/settings/_describe",
            &["settings"],
            {
                let service = Arc::clone(&service);
                move |req: &mut Request<'_>, resp: &mut Response<'_>| service.describe(req, resp)
            },
        )?
        .route(Method::Put, "/_cluster/settings", READ_PARAMS, {
            let service = Arc::clone(&service);
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.update(req, resp)
        })?
        .route(
            Method::Put,
            "/_plugins/_query/settings",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.update_query(req, resp),
        )
}
