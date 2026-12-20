//! `/_plugins/geospatial/ip2geo/datasource`: create, read, change, list and
//! delete the datasources, and run their refreshes.
//!
//! A refresh downloads a file, so it never runs inside a request: a create or
//! a change of the endpoint starts it on its own thread, at most one a
//! datasource at a time, and a datasource that has no table yet reads as
//! `CREATING`, or `CREATE_FAILED` with the reason once the refresh failed.
//! A node ticks once an hour to start the refresh of each datasource whose
//! slot it wins (`tick`); a node with none makes one read of the schedule.

mod job;
mod tick;

pub use job::RefreshKind;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};

use oss_blob::BlobStore;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use serde_json::{Map, Value, json};

use crate::ip2geo::{
    Datasources, Definition, PutError, Refresher, Schedule, StoreError, TableStore,
};
use crate::ml_route::Outbound;
use crate::route_util::{read_body_or, refuse};

/// The most bytes of a request's body.
const MAX_BODY: usize = 16 * 1024;

/// The query parameters these routes accept.
const PARAMS: &[&str] = &["timeout", "master_timeout", "cluster_manager_timeout"];

/// The routes' patterns.
const ALL: &str = "/_plugins/geospatial/ip2geo/datasource";
const ONE: &str = "/_plugins/geospatial/ip2geo/datasource/{name}";
const STATS: &str = "/_plugins/geospatial/ip2geo/_stats";
const SETTINGS: &str = "/_plugins/geospatial/ip2geo/datasource/{name}/_settings";

/// What the refresh of one datasource needs, shared with its thread.
struct Shared {
    outbound: Outbound,
    allowed: Vec<String>,
    max_download: u64,
    spool: PathBuf,
    tables: TableStore,
    failed: Mutex<HashMap<String, String>>,
    running: Mutex<HashSet<String>>,
}

/// Serves the datasource routes.
pub struct Ip2Geo {
    sources: Datasources,
    schedule: Schedule,
    shared: Arc<Shared>,
    /// Set once the shared job loop owns the hourly tick, so the node's own
    /// ticker thread stands down.
    adopted: AtomicBool,
    /// The time between refresh ticks.
    tick: std::time::Duration,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn bad(reason: impl Into<String>) -> RestError {
    refuse(400, "illegal_argument_exception", reason)
}

fn failed(e: &StoreError) -> RestError {
    match e {
        StoreError::Name(why) => bad(why.clone()),
        other => refuse(500, "exception", other.to_string()),
    }
}

fn not_found(name: &str) -> RestError {
    refuse(
        404,
        "resource_not_found_exception",
        format!("datasource [{name}] does not exist"),
    )
}

impl Ip2Geo {
    /// A service over the datasources under `base` in `store`, downloading
    /// through `outbound` from `allowed` hosts, at most `max_download` bytes
    /// a refresh, spooling in `spool`.
    ///
    /// # Errors
    ///
    /// A base that is not empty and does not end in `/`.
    pub fn new(
        store: &Arc<dyn BlobStore>,
        base: &str,
        outbound: Outbound,
        allowed: Vec<String>,
        max_download: u64,
        spool: PathBuf,
    ) -> Result<Self, StoreError> {
        Ok(Self {
            sources: Datasources::new(store, base)?,
            schedule: Schedule::new(store, base).map_err(|e| StoreError::Name(e.to_string()))?,
            adopted: AtomicBool::new(false),
            tick: std::time::Duration::from_secs(tick::DEFAULT_TICK_SECS),
            shared: Arc::new(Shared {
                outbound,
                allowed,
                max_download,
                spool,
                tables: TableStore::new(store, base)?,
                failed: Mutex::new(HashMap::new()),
                running: Mutex::new(HashSet::new()),
            }),
        })
    }

    /// This service with `tick` as the time between refresh ticks.
    #[must_use]
    pub fn with_tick(mut self, tick: std::time::Duration) -> Self {
        self.tick = tick;
        self
    }

    /// The time between refresh ticks (`serverless.geospatial.refresh_tick_seconds`).
    #[must_use]
    pub fn tick_period(&self) -> std::time::Duration {
        self.tick
    }

    fn name(req: &Request<'_>) -> Result<String, RestError> {
        req.path_param("name")
            .map(|n| n.into_owned())
            .ok_or_else(|| bad("a datasource name is required"))
    }

    /// The fields a body may carry: `endpoint` and `update_interval_in_days`.
    fn fields(req: &mut Request<'_>) -> Result<Map<String, Value>, RestError> {
        let body = read_body_or(req, MAX_BODY, &|| bad("the body is over 16 KiB"))?;
        if body.iter().all(u8::is_ascii_whitespace) {
            return Ok(Map::new());
        }
        let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&body) else {
            return Err(bad("the body is a JSON object"));
        };
        if let Some(key) = map
            .keys()
            .find(|k| !matches!(k.as_str(), "endpoint" | "update_interval_in_days"))
        {
            return Err(bad(format!("unknown field [{key}]")));
        }
        Ok(map)
    }

    fn apply(map: &Map<String, Value>, mut def: Definition) -> Result<Definition, RestError> {
        if let Some(v) = map.get("endpoint") {
            v.as_str()
                .ok_or_else(|| bad("endpoint is a string"))?
                .clone_into(&mut def.endpoint);
        }
        if let Some(v) = map.get("update_interval_in_days") {
            def.update_interval_in_days = v
                .as_u64()
                .ok_or_else(|| bad("update_interval_in_days is a whole number"))?;
        }
        Ok(def)
    }

    fn create(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = Self::name(req)?;
        let def = Self::apply(&Self::fields(req)?, Definition::default())?;
        match self.sources.get(&name) {
            Ok(None) => {}
            Ok(Some(_)) => {
                return Err(refuse(
                    400,
                    "resource_already_exists_exception",
                    format!("datasource [{name}] already exists"),
                ));
            }
            Err(e) => return Err(failed(&e)),
        }
        self.sources.put(&name, &def).map_err(|e| match e {
            PutError::Store(e) => failed(&e),
            other => bad(other.to_string()),
        })?;
        self.start(&name, &def.endpoint);
        self.track(&name, def.update_interval_in_days);
        acknowledged(resp)
    }

    fn change(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = Self::name(req)?;
        let map = Self::fields(req)?;
        let current = self
            .sources
            .get(&name)
            .map_err(|e| failed(&e))?
            .ok_or_else(|| not_found(&name))?;
        let def = Self::apply(&map, current.clone())?;
        self.sources.put(&name, &def).map_err(|e| match e {
            PutError::Store(e) => failed(&e),
            other => bad(other.to_string()),
        })?;
        if def.endpoint != current.endpoint {
            self.start(&name, &def.endpoint);
        }
        acknowledged(resp)
    }

    fn delete(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = Self::name(req)?;
        if !self.sources.delete(&name).map_err(|e| failed(&e))? {
            return Err(not_found(&name));
        }
        self.untrack(&name);
        lock(&self.shared.failed).remove(&name);
        acknowledged(resp)
    }

    fn describe(&self, name: &str, def: &Definition) -> Result<Value, StoreError> {
        let mut out = json!({
            "name": name,
            "endpoint": def.endpoint,
            "update_interval_in_days": def.update_interval_in_days,
        });
        if let Some(marker) = self.shared.tables.marker(name)? {
            out["state"] = json!("AVAILABLE");
            out["database"] = json!({
                "version": marker.version,
                "fields": marker.schema.columns(),
                "ipv4_ranges": marker.v4_ranges,
                "ipv6_ranges": marker.v6_ranges,
            });
        } else if let Some(why) = lock(&self.shared.failed).get(name) {
            out["state"] = json!("CREATE_FAILED");
            out["error"] = json!(why);
        } else {
            out["state"] = json!("CREATING");
        }
        Ok(out)
    }

    fn get_one(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = Self::name(req)?;
        let def = self
            .sources
            .get(&name)
            .map_err(|e| failed(&e))?
            .ok_or_else(|| not_found(&name))?;
        let one = self.describe(&name, &def).map_err(|e| failed(&e))?;
        resp.send(
            200,
            JSON,
            json!({"datasources": [one]}).to_string().as_bytes(),
        )
    }

    fn list(&self, _req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let mut all = Vec::new();
        for name in self.sources.names().map_err(|e| failed(&e))? {
            if let Some(def) = self.sources.get(&name).map_err(|e| failed(&e))? {
                all.push(self.describe(&name, &def).map_err(|e| failed(&e))?);
            }
        }
        resp.send(
            200,
            JSON,
            json!({"datasources": all}).to_string().as_bytes(),
        )
    }

    /// How many datasources there are, by state, and the ranges the available
    /// ones hold. One GET a datasource, no LIST beyond the name listing (one
    /// LIST a datasource plus one on the default state store: row
    /// `ip2geo.names.lists`).
    fn stats(&self, _req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let (mut count, mut available, mut creating, mut create_failed) = (0u64, 0u64, 0u64, 0u64);
        let (mut v4, mut v6) = (0u64, 0u64);
        for name in self.sources.names().map_err(|e| failed(&e))? {
            count = count.saturating_add(1);
            if let Some(marker) = self.shared.tables.marker(&name).map_err(|e| failed(&e))? {
                available = available.saturating_add(1);
                v4 = v4.saturating_add(marker.v4_ranges);
                v6 = v6.saturating_add(marker.v6_ranges);
            } else if lock(&self.shared.failed).contains_key(&name) {
                create_failed = create_failed.saturating_add(1);
            } else {
                creating = creating.saturating_add(1);
            }
        }
        let answer = json!({"datasources": {
            "count": count,
            "available": available,
            "creating": creating,
            "create_failed": create_failed,
            "ipv4_ranges": v4,
            "ipv6_ranges": v6,
        }});
        resp.send(200, JSON, answer.to_string().as_bytes())
    }

    /// Starts a refresh of `name` on a thread of its own unless one is running.
    fn start(&self, name: &str, endpoint: &str) {
        let (shared, name, endpoint) = (
            Arc::clone(&self.shared),
            name.to_owned(),
            endpoint.to_owned(),
        );
        if !lock(&shared.running).insert(name.clone()) {
            return;
        }
        let done = Arc::clone(&shared);
        let spawned = std::thread::Builder::new()
            .name("ip2geo-refresh".to_owned())
            .spawn(move || shared.refresh_marked(&name, &endpoint));
        if spawned.is_err() {
            // The thread never ran: nothing holds the name.
            lock(&done.running).clear();
        }
    }

    /// Refreshes `name` on the calling thread unless one is running.
    fn refresh_here(&self, name: &str, endpoint: &str) {
        if lock(&self.shared.running).insert(name.to_owned()) {
            self.shared.refresh_marked(name, endpoint);
        }
    }
}

impl Shared {
    /// Runs the refresh of a name already in `running`, records a failure, and
    /// takes the name out.
    fn refresh_marked(&self, name: &str, endpoint: &str) {
        lock(&self.failed).remove(name);
        let _ = std::fs::create_dir_all(&self.spool);
        let result = Refresher {
            outbound: &self.outbound,
            allowed: &self.allowed,
            max_download_bytes: self.max_download,
            max_csv_bytes: self.max_download.saturating_mul(8),
            spool_dir: &self.spool,
            tables: &self.tables,
        }
        .refresh(name, endpoint);
        if let Err(e) = result {
            lock(&self.failed).insert(name.to_owned(), e.to_string());
        }
        lock(&self.running).remove(name);
    }
}

fn acknowledged(resp: &mut Response<'_>) -> Result<(), RestError> {
    resp.send(200, JSON, br#"{"acknowledged":true}"#)
}

/// Mounts the datasource routes and returns the service. The download bound
/// (`serverless.geospatial.max_download_bytes`) and the refresh tick
/// (`serverless.geospatial.refresh_tick_seconds`) come from `config`; the
/// allowed hosts come from `OSS_GEOSPATIAL_HOSTS` and the outbound rules the
/// connectors use from the node's environment.
///
/// # Errors
///
/// A route the router already holds.
pub fn routes(router: Router, service: Arc<Ip2Geo>) -> Result<Router, RouteError> {
    let s = |f: fn(&Ip2Geo, &mut Request<'_>, &mut Response<'_>) -> Result<(), RestError>| {
        let service = Arc::clone(&service);
        move |req: &mut Request<'_>, resp: &mut Response<'_>| f(&service, req, resp)
    };
    router
        .route(Method::Put, ONE, PARAMS, s(Ip2Geo::create))?
        .route(Method::Put, SETTINGS, PARAMS, s(Ip2Geo::change))?
        .route(Method::Get, ONE, PARAMS, s(Ip2Geo::get_one))?
        .route(Method::Get, ALL, PARAMS, s(Ip2Geo::list))?
        .route(Method::Get, STATS, PARAMS, s(Ip2Geo::stats))?
        .route(Method::Delete, ONE, PARAMS, s(Ip2Geo::delete))
}

/// The host the stock manifest and its files are on.
const STOCK_HOST: &str = "geoip.maps.opensearch.org";

/// The hosts datasources may fetch from: `OSS_GEOSPATIAL_HOSTS`, a comma
/// separated list, or the stock host.
fn hosts_from_env() -> Vec<String> {
    let listed: Vec<String> = std::env::var("OSS_GEOSPATIAL_HOSTS")
        .ok()
        .map(|v| {
            v.split(',')
                .map(|h| h.trim().to_ascii_lowercase())
                .filter(|h| !h.is_empty())
                .collect()
        })
        .unwrap_or_default();
    if listed.is_empty() {
        // ALLOC: one host, once.
        vec![STOCK_HOST.to_owned()]
    } else {
        listed
    }
}

/// Mounts the datasource routes and returns the service, for the node's environment: hosts from
/// `OSS_GEOSPATIAL_HOSTS`, the download bound from
/// `max_download` bytes (`serverless.geospatial.max_download_bytes`) and the time between ticks, the outbound rules the connectors use.
///
/// # Errors
///
/// A base the store refuses or a route the router already holds.
pub fn mount(
    router: Router,
    store: &Arc<dyn BlobStore>,
    config: &crate::assemble_config::Config,
) -> Result<(Router, Arc<Ip2Geo>), crate::assemble::AssembleError> {
    use crate::assemble::AssembleError;
    let (base, max, tick_secs) = (
        &*config.base,
        config.geo_max_download_bytes,
        config.geo_tick_secs,
    );
    let outbound = Outbound::new(
        crate::notifications_route::system_lookup(),
        crate::ml_route::Policy::from_env(),
        crate::ml_route::Limits::default(),
    );
    let service = Ip2Geo::new(
        store,
        base,
        outbound,
        hosts_from_env(),
        max,
        std::env::temp_dir().join("oss-ip2geo"),
    )
    .map_err(|e| AssembleError::Store(e.to_string()))?;
    let service = Arc::new(service.with_tick(std::time::Duration::from_secs(tick_secs)));
    tick::spawn(&service, service.tick_period());
    let router = router
        .mount_for("geospatial", |router| routes(router, Arc::clone(&service)))
        .map_err(AssembleError::Route)?;
    Ok((router, service))
}
