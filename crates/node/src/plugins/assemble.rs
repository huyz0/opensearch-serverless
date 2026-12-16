//! Putting the plugin system on a node: read the policy, load the registry
//! against the routes the router already holds, mount the ready plugins and
//! the status route (docs/specs/plugin-system AC-3, AC-11).

use std::collections::HashMap;
use std::sync::Arc;

use oss_ext::host::Backend;
use oss_ext::native::NativeInstance;
use oss_rest::{Method, Request, Response, RestError, RouteError, RouteRegistration, Router};

use super::builtin::Builtin;
#[cfg(feature = "plugins-native")]
use super::policy::PolicyTier;
#[cfg(feature = "writer")]
use super::registry::State;
use super::registry::{Registry, Taken};
use super::status::Status;
use super::{Dispatcher, Policy, mount};

/// The status route's path.
pub const STATUS_PATH: &str = "/_plugins/_serverless/plugins";

/// Why the plugin system could not be put on the node.
#[derive(Debug)]
pub enum InstallError {
    /// The policy text was refused.
    Policy(String),
    /// The router refused a route.
    Route(RouteError),
}

/// The built-in plugins with a route served now, and how many each has.
pub(super) fn served(routes: &[RouteRegistration]) -> Vec<(&'static Builtin, usize)> {
    super::builtin::present(
        routes
            .iter()
            .filter(|route| route.live())
            .filter_map(|route| route.owner),
    )
}

/// Reads `policy_text`, loads the plugins it names from `linked`, and mounts
/// their routes and the status route on `router`. `backend` is what the
/// plugins' host operations reach.
///
/// # Errors
///
/// A policy that does not parse, or a route the router refuses.
pub fn install(
    router: Router,
    policy_text: &str,
    linked: &HashMap<String, Arc<dyn NativeInstance>>,
    backend: &Arc<dyn Backend>,
    now: fn() -> u64,
    bus: &crate::lifecycle_bus::Bus,
) -> Result<Router, InstallError> {
    let policy = if policy_text.trim().is_empty() {
        Policy::default()
    } else {
        Policy::parse(policy_text).map_err(|e| InstallError::Policy(e.to_string()))?
    };
    // Every built-in route stays taken whatever its switch says: it is
    // registered, and the switch can turn it on while the node runs.
    let routes: Vec<_> = router.registrations().collect();
    // The membership-backed handlers only mount on writer builds.
    #[cfg(feature = "writer")]
    let late_get_routes = [crate::nodes_route::dangling::PATH]
        .into_iter()
        .chain(crate::nodes_route::LATE_METRIC_ROUTES.iter().copied());
    #[cfg(not(feature = "writer"))]
    let late_get_routes = std::iter::empty::<&str>();
    let builtin: Vec<Taken> = routes
        .iter()
        .map(|route| Taken {
            method: route.method.map(|m| m.as_str().to_owned()),
            pattern: route.pattern.to_owned(),
            holder: route.owner.map_or_else(
                || "a built-in route".to_owned(),
                |owner| format!("the built-in plugin {owner}"),
            ),
        })
        .chain(late_get_routes.map(|path| Taken {
            // ALLOC: one startup reservation for each late built-in route.
            method: Some(Method::Get.as_str().to_owned()),
            pattern: path.to_owned(),
            holder: "a built-in route".to_owned(),
        }))
        .collect();
    let reserved: Vec<&str> = super::builtin::BUILTINS.iter().map(|b| b.id).collect();
    let registry = Arc::new(Registry::load_beside(
        &policy, linked, &builtin, &reserved, backend,
    ));
    let router = mount(router, &registry, now).map_err(InstallError::Route)?;
    bus.set_registry(Arc::clone(&registry));
    let events = Arc::new(Dispatcher::start(&registry, now));
    bus.set(Arc::clone(&events) as Arc<dyn crate::lifecycle_bus::Events>);
    bus.publish("node.started", "", "", now());
    let status = Status::new(&registry);
    router
        .route(
            Method::Get,
            STATUS_PATH,
            &[],
            move |_: &mut Request<'_>, resp: &mut Response<'_>| -> Result<(), RestError> {
                status.send(resp, &served(&routes), &events)
            },
        )
        .map_err(InstallError::Route)
}

/// What the node serves a plugin's host operations from, besides `index.docs`.
#[cfg(feature = "writer")]
pub(crate) struct HostSinks {
    /// The `job.*` operations.
    pub jobs: Arc<dyn oss_ext::job::JobSink>,
    /// The `schedule.*` operations.
    pub schedules: Arc<dyn oss_ext::schedule::ScheduleSink>,
    /// The `search` operation.
    pub search: Arc<dyn oss_ext::search::SearchSink>,
    /// The `egress` operation.
    pub egress: Arc<dyn oss_ext::egress::EgressSink>,
    /// Every operation none of the above serves.
    pub behind: Arc<dyn Backend>,
}

#[cfg(feature = "writer")]
/// [`install`] for the node's own assembly: no plugin is linked into this
/// build, the wall clock drives the breakers, and `index.docs` writes through
/// the same service as `_bulk`.
///
/// # Errors
///
/// What [`install`] refuses, as the node's assembly error.
pub(crate) fn install_configured(
    router: Router,
    policy_text: &str,
    bulk: &Arc<crate::bulk_route::BulkService>,
    sinks: HostSinks,
    bus: &crate::lifecycle_bus::Bus,
    modules: &HashMap<String, Arc<dyn NativeInstance>>,
    (topics, store, settings, hint_gap): (
        crate::meta_hint::Topics,
        Arc<dyn oss_blob::BlobStore>,
        &crate::plugin_gates::settings::PluginSettings,
        std::time::Duration,
    ),
) -> Result<Router, crate::assemble_error::AssembleError> {
    use crate::assemble_error::AssembleError;
    use oss_ext::doc_sink::{DocSink, DocSinkBackend};
    use oss_ext::egress::EgressBackend;
    use oss_ext::job::JobBackend;
    use oss_ext::schedule::ScheduleBackend;
    use oss_ext::search::SearchBackend;
    let HostSinks {
        jobs,
        schedules,
        search,
        egress,
        behind,
    } = sinks;
    let hints = Arc::new(super::PluginTopics::for_node(
        topics,
        bus.clone(),
        store,
        hint_gap,
    ));
    let behind: Arc<dyn Backend> = Arc::new(oss_ext::meta_topics::TopicBackend::new(
        Arc::clone(&hints) as Arc<dyn oss_ext::meta_topics::TopicSink>,
        behind,
    ));
    let behind: Arc<dyn Backend> = Arc::new(oss_ext::caller::CallerBackend::new(
        Arc::new(StderrLog),
        behind,
        crate::clock::now_millis,
    ));
    let router = install(
        router,
        policy_text,
        modules,
        &(Arc::new(JobBackend::new(
            jobs,
            Arc::new(SearchBackend::new(
                search,
                Arc::new(EgressBackend::new(
                    egress,
                    Arc::new(ScheduleBackend::new(
                        schedules,
                        Arc::new(DocSinkBackend::new(
                            Arc::clone(bulk) as Arc<dyn DocSink>,
                            behind,
                        )),
                    )),
                )),
            )),
        )) as Arc<dyn Backend>),
        crate::clock::now_millis,
        bus,
    )
    .map_err(|e| match e {
        InstallError::Route(r) => AssembleError::Route(r),
        InstallError::Policy(why) => AssembleError::Plugins(why),
    })?;
    match bus.registry() {
        Some(registry) => {
            settings.declare(registry.plugins().iter().filter_map(|p| {
                (*p.state() == State::Ready)
                    .then(|| p.manifest().map(|m| (m.id(), m.settings())))
                    .flatten()
            }));
            super::mount_topics(router, &registry, hints).map_err(AssembleError::Route)
        }
        None => Ok(router),
    }
}

/// The plugins the node's policy loads from outside the binary: its WASM
/// modules, read from the store, and its native libraries, read from the
/// paths it names. Empty when the policy is empty or names none.
#[cfg(feature = "writer")]
#[cfg_attr(
    not(all(feature = "plugins-grpc", feature = "plugins-native")),
    allow(unused_variables)
)]
pub(crate) fn configured_modules(
    policy_text: &str,
    store: &dyn oss_blob::BlobStore,
    base: &str,
    budget: &oss_mem::MemoryBudget,
    grpc: bool,
    native: bool,
    native_stuck: super::NativeStuck,
) -> HashMap<String, Arc<dyn NativeInstance>> {
    #[allow(unused_mut)]
    let mut modules = wasm_modules(policy_text, store, base, budget);
    #[cfg(feature = "plugins-native")]
    if !native && let Ok(policy) = Policy::parse(policy_text) {
        for name in native_ignored(&policy) {
            oss_obs::warn!(
                "serverless.plugins.native.enabled is false; the plugin's library is not read",
                plugin = &name.to_string()
            );
        }
    } else if let Ok(policy) = Policy::parse(policy_text) {
        let stuck = Arc::new(super::StuckPolicy::new(native_stuck, super::request_exit));
        let host = super::NativeHost {
            guard: &crash_guard(),
            stuck: &stuck,
            budget: Some(budget),
        };
        modules.extend(super::native_load::load_guarded(
            &policy,
            &native_dir(),
            &host,
        ));
    }
    #[cfg(feature = "plugins-grpc")]
    if grpc && let Ok(policy) = Policy::parse(policy_text) {
        modules.extend(super::grpc_load::load_grpc(&policy, budget));
    }
    modules
}

/// The names of the policy's entries that load a native library, which the
/// node ignores while `serverless.plugins.native.enabled` is false.
#[cfg(feature = "plugins-native")]
pub(super) fn native_ignored(policy: &Policy) -> Vec<&str> {
    policy
        .entries()
        .iter()
        .filter(|e| e.tier == PolicyTier::Native && e.library.is_some())
        .map(|e| e.name.as_str())
        .collect() // ALLOC: start-time, one name per policy entry.
}

/// Where verified private copies of native libraries are written:
/// `OSS_PLUGINS_DIR`, or `oss-plugins` under the system's temporary directory.
#[cfg(feature = "plugins-native")]
fn native_dir() -> std::path::PathBuf {
    std::env::var_os("OSS_PLUGINS_DIR")
        .map_or_else(|| std::env::temp_dir().join("oss-plugins"), Into::into)
}

/// The crash-loop guard's files: `OSS_PLUGINS_STATE_DIR`, or `state` under
/// the private copies' directory. Node-local and advisory, never the store.
#[cfg(feature = "plugins-native")]
fn crash_guard() -> oss_ext_native::guard::CrashGuard {
    let dir = std::env::var_os("OSS_PLUGINS_STATE_DIR")
        .map_or_else(|| native_dir().join("state"), Into::into);
    oss_ext_native::guard::CrashGuard::new(dir)
}

/// Removes the crash-loop guard's markers at a clean shutdown, so the native
/// plugins active in this run are not counted as crashed; answers how many.
#[cfg(feature = "plugins-native")]
pub fn release_crash_markers() -> usize {
    crash_guard().release()
}

/// The WASM modules the node's policy names, read from the store: one GET each
/// at start, none when the policy is empty or names none.
#[cfg(all(feature = "writer", feature = "extensions"))]
fn wasm_modules(
    policy_text: &str,
    store: &dyn oss_blob::BlobStore,
    base: &str,
    budget: &oss_mem::MemoryBudget,
) -> HashMap<String, Arc<dyn NativeInstance>> {
    Policy::parse(policy_text).map_or_else(
        |_| HashMap::new(),
        |p| super::wasm_load::load_modules(&p, store, base, budget),
    )
}

/// Without the extension host there are no modules to read.
#[cfg(all(feature = "writer", not(feature = "extensions")))]
fn wasm_modules(
    _: &str,
    _: &dyn oss_blob::BlobStore,
    _: &str,
    _: &oss_mem::MemoryBudget,
) -> HashMap<String, Arc<dyn NativeInstance>> {
    HashMap::new()
}

/// Where a plugin's `log` lines go: the node's standard error, tagged with the plugin.
#[cfg(feature = "writer")]
struct StderrLog;

#[cfg(feature = "writer")]
impl oss_ext::caller::LogSink for StderrLog {
    fn line(&self, plugin: &str, line: &str) {
        oss_obs::info!("plugin log line", plugin = plugin, line = line);
    }
}
