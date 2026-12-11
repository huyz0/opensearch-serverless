//! `GET` and `PUT /_cluster/settings`: the cluster config register at the
//! surface a caller reaches.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/rest/ClusterSettingsHandler.java`.
//! What a body may say and the words of each refusal are
//! `oss_coordinator::cluster::settings`'s; this reads the register and writes
//! it.

mod describe;
#[path = "query_settings.rs"]
mod query_settings;

use std::io::Write;
use std::sync::Arc;

use oss_blob::BlobStore;
use oss_coordinator::cluster::settings::{
    BUCKET_KEY, CHECKPOINT_KEY, REFRESH_VISIBILITY_KEY, REPLICATION_KEY, SEGMENT_PLACEMENT_KEY,
    Setting, Shown, TAIL_OVERLAY_KEY, ack_body, parse_update_noted, settings_body_with,
};
use oss_format::{ClusterSettings, MAX_CLUSTER_SETTINGS_BYTES, Setting as Held};
use oss_meta::{ClusterConfig, MetaError};
use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};
use oss_types::settings::Registry;

use crate::route_util::{flag, refuse, refused};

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
}

/// The keys the register holds that the Java shell reads and this node's
/// registry does not define: checked by the coordinator, never warned of.
const SHELL_KEYS: &[&str] = &[
    BUCKET_KEY,
    SEGMENT_PLACEMENT_KEY,
    TAIL_OVERLAY_KEY,
    REFRESH_VISIBILITY_KEY,
    REPLICATION_KEY,
    CHECKPOINT_KEY,
];

/// Whether `key` is an awareness setting EBS copies read: the attributes,
/// or an attribute's forced values.
fn is_awareness(key: &str) -> bool {
    key == oss_cluster::zones::AWARENESS_ATTRIBUTES
        || key
            .strip_prefix("cluster.routing.allocation.awareness.force.")
            .is_some_and(|rest| rest.ends_with(".values"))
}

/// Whether `key` names a replication remote's store, which the remote check reads.
fn is_remote_store(key: &str) -> bool {
    key.strip_prefix("cluster.remote.")
        .and_then(|rest| rest.split_once('.'))
        .is_some_and(|(alias, field)| !alias.is_empty() && field.starts_with("store"))
}

/// Checks the settings an update sets against `registry`: a value a
/// registered setting refuses, and any `index.serverless.` key, refuse the
/// update; a key that nothing on this node reads is named in a warning.
fn registry_check(
    registry: &Registry,
    plugin: Option<&crate::plugin_gates::settings::PluginSettings>,
    settings: &[Setting],
    warnings: &mut Vec<String>,
) -> Result<(), RestError> {
    for (key, value) in settings {
        // Whether a setting may change while a node runs is not judged here:
        // the register is read by Java nodes too, which follow keys this
        // node reads once at boot.
        let known = registry
            .get(key)
            .or_else(|| plugin.and_then(|p| p.get(key)));
        let refused = match known {
            Some(setting) => value
                .as_deref()
                .and_then(|v| setting.check(v).err())
                .map(|e| e.message),
            None if key.starts_with(oss_types::settings::INDEX_PREFIX) => registry
                .check_update(key, value.as_deref())
                .err()
                .map(|e| e.message),
            None => crate::cluster_plugin_keys::refusal(key, value.as_deref())
                .or_else(|| crate::copy_tuning::refusal(key, value.as_deref()))
                .or_else(|| crate::disk_class::refusal(key, value.as_deref())),
        };
        if let Some(message) = refused {
            // ALLOC: error path; the refusal's words.
            return Err(refuse(400, "illegal_argument_exception", message));
        }
        if known.is_some() || key.starts_with(oss_types::settings::INDEX_PREFIX) {
            continue;
        }
        if value.is_some()
            && !SHELL_KEYS.contains(&key.as_str())
            && !crate::copy_tuning::KEYS.contains(&key.as_str())
            && !crate::disk_class::KEYS.contains(&key.as_str())
            && !is_awareness(key)
            && !is_remote_store(key)
        {
            // ALLOC: one message a key nothing reads, bounded by the body.
            warnings.push(format!(
                "[{key}] is stored and not read by this node: it is not a setting this node defines"
            ));
        }
    }
    Ok(())
}

fn shown(settings: &ClusterSettings) -> Vec<(String, Shown)> {
    // ALLOC: one entry a setting, bounded by the register's size limit.
    settings
        .settings()
        .iter()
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
        store: Arc<dyn BlobStore>,
        base: &str,
        commit_period_millis: u64,
    ) -> Result<Self, MetaError> {
        Ok(Self {
            config: ClusterConfig::new(store, base)?,
            commit_period_millis,
            remotes: None,
            registry: None,
            plugin_settings: None,
            gates: None,
            fleet: None,
        })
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

    /// `GET /_cluster/settings`.
    pub fn read(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let flat = flag(req, "flat_settings", false);
        let defaults = flag(req, "include_defaults", false);
        let mut buf = Self::buffer(req)?;
        let value = self.config.read(&mut buf).map_err(|e| failed(&e))?;
        let held = shown(&value.settings);
        // A node with the plugin gates also declares the plugin's settings.
        let plugin = if defaults && self.gates.is_some() {
            crate::cluster_plugin_defaults::ism_defaults(&held)
        } else {
            Vec::new()
        };
        let body = settings_body_with(&held, flat, defaults.then_some(plugin.as_slice()));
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
        let written = self
            .config
            .update_checked(&changes, &mut buf, &|merged| {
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
            })
            .map_err(|e| failed(&e))?;
        if let Some(gates) = &self.gates {
            gates.apply(&written);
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

/// Whether an update naming `key` is judged by [`check_ebs_shape`]: the
/// switch, the copy cap, the zone count or an awareness setting the zones
/// are read from.
fn names_ebs_shape(key: &str) -> bool {
    use crate::copies_setting::{MAX_COPIES, MIN_ZONES, STORAGE_EBS_ENABLED};
    [STORAGE_EBS_ENABLED.key(), MAX_COPIES.key(), MIN_ZONES.key()].contains(&key)
        || is_awareness(key)
}

/// Refuses a register, as an update leaves it, that has
/// `serverless.storage.ebs.enabled` on under a shape (as the copy gates
/// read it) whose cap or zones are under an `ebs` index's floor: the cap
/// would cut its copies, and its copies could share a zone.
fn check_ebs_shape(merged: &dyn oss_types::settings::Source) -> Result<(), String> {
    use crate::copies_setting::{EBS_MIN_COPIES, MIN_ZONES, STORAGE_EBS_ENABLED};
    if STORAGE_EBS_ENABLED.get(merged) != Ok(true) {
        return Ok(());
    }
    let shape = crate::copy_gate::Shape::read(merged);
    // A refused zone count leaves the gate at the setting's default.
    let default_zones = usize::try_from(MIN_ZONES.default()).unwrap_or(0);
    let zones = shape.zones.unwrap_or(default_zones);
    if shape.cap < EBS_MIN_COPIES || zones < EBS_MIN_COPIES {
        // ALLOC: refusal path; one message.
        return Err(format!(
            "copies are cut to [{}] in [{zones}] zones while {} is true: an ebs index keeps at \
             least {EBS_MIN_COPIES} copies in {EBS_MIN_COPIES} zones (serverless.copies.max, \
             serverless.copies.min_zones, cluster.routing.allocation.awareness.force)",
            shape.cap,
            STORAGE_EBS_ENABLED.key()
        ));
    }
    Ok(())
}

/// Why an update turning `serverless.storage.ebs.enabled` on is refused:
/// a member `fleet` last saw does not serve `ebs` indices. `None` for any
/// other update.
fn ebs_switch_refusal(settings: &[Setting], fleet: &crate::writer::LiveLeases) -> Option<String> {
    let switch = &crate::copies_setting::STORAGE_EBS_ENABLED;
    let on = settings
        .iter()
        .filter(|(k, _)| k == switch.key())
        .any(|(_, v)| {
            v.as_deref()
                .is_some_and(|v| switch.parse(v.trim()) == Ok(true))
        });
    let why = on.then(|| fleet.lacking_ebs()).flatten()?;
    // ALLOC: refusal path; one message.
    Some(format!("{} cannot be turned on: {why}", switch.key()))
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
