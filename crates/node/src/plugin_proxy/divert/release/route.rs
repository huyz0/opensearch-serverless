//! `POST /{index}/_serverless/release` releases an index the stock cluster
//! lists into this cluster's catalog, and `GET` on the same path reads how
//! far it went (ADR 0218 section 9; spec `docs/specs/unlisted-indices`).
//!
//! A start checks everything first and records the release; a repeat
//! once the runner's claim ran out takes it over. No node scans for
//! releases: one resumes only when a caller asks again. The run goes on in
//! a thread of its own unless `wait_for_completion=true`, which holds the
//! request, and an HTTP worker, until the run ends. Both routes are
//! `all_access`, the only gate: a stock cluster running the security
//! plugin is refused, and no caller's credentials are sent to Java.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use oss_blob::BlobStore;
use oss_coordinator::indices::admin::check_name;
use oss_doc::mapping::json::write_str;
use oss_mem::MemoryBudget;
use oss_rest::{Exception, JSON, Method, Request, Response, RestError, RouteError, Router};

use super::super::Upstream;
use super::java_calls::JavaHttp;
use super::local::Here;
use super::ports::{Ports, Waits};
use super::record::{self, Held};
use super::runner::{self, Ended};
use super::source::StockSource;
use crate::doc_route::scratch::{Detached, Scratch};
use crate::index_delete::DeleteService;
use crate::index_route::IndexService;
use crate::settings_route::SettingsService;

/// Releases a node runs at once.
const MAX_RUNNING: usize = 8;
/// Ended releases a node remembers for `GET`, the oldest dropped first.
const MAX_ENDED: usize = 1_024;
/// How long a route node keeps a name its catalog does not hold, in
/// milliseconds.
const ABSENT_KEPT: u64 = super::super::misses::MAX_ABSENT_AGE.as_secs() * 1_000;
/// Added to the wait before Java's delete, in milliseconds.
const MARGIN: u64 = 30_000;
/// The longest a connection retransmits a write before it fails, on
/// Linux's defaults, in milliseconds.
const RETRANSMIT_TAIL: u64 = 960_000;
/// The wait for a connect to the stock cluster.
const CONNECT: Duration = Duration::from_secs(3);
/// The wait for an answer's head and each read after.
const TIMEOUT: Duration = Duration::from_secs(60);

/// The release routes of one node.
pub(crate) struct Releases {
    upstream: Arc<Upstream>,
    indices: Arc<IndexService>,
    settings: Arc<SettingsService>,
    deletes: Arc<DeleteService>,
    store: Arc<dyn BlobStore>,
    base: String,
    /// This node and process, as records name their runner.
    runner: String,
    /// How long a route node trusts what it read of the catalog.
    window: Duration,
    /// Sleeps a release's waits, in milliseconds.
    sleep: fn(u64),
    budget: MemoryBudget,
    /// The route node's own questions: a release asks Java as itself.
    agent: crate::plugin_proxy::divert::identity::Own,
    /// The names released here now.
    running: Mutex<HashSet<String>>,
    /// How releases run here ended, by name, in the order they ended.
    ended: Mutex<VecDeque<(String, String)>>,
}

/// A name's place among the releases running here, given back on drop.
struct Slot {
    service: Arc<Releases>,
    name: String,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.service
            .running
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.name);
    }
}

/// What a run is given: the release held, and the stock cluster.
struct Job {
    slot: Slot,
    held: Held,
    origin: Arc<str>,
    source: StockSource,
}

fn refuse(status: u16, kind: &'static str, reason: impl Into<String>) -> RestError {
    RestError::exception(status, Exception::new(kind, reason.into()))
}

/// Milliseconds since the epoch.
fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `wait_for_completion`, false unless `true`.
fn waits(req: &Request<'_>) -> Result<bool, RestError> {
    match req.param("wait_for_completion").as_deref() {
        None | Some("false") => Ok(false),
        Some("true") => Ok(true),
        Some(other) => Err(RestError::illegal_argument(format!(
            "wait_for_completion is true or false, not [{other}]"
        ))),
    }
}

/// How a run ended, as an answer and a status.
fn answer(name: &str, id: &str, ended: &Ended) -> (u16, String) {
    let (status, word, reason) = match ended {
        Ended::Released(note) => (200, "released", note.as_deref()),
        Ended::DeletedInJava => (200, "deleted_in_stock_cluster", None),
        Ended::GaveUp(why) => (200, "gave_up", Some(why.as_str())),
        Ended::Lost => (409, "lost", None),
        Ended::Stuck(why) => (503, "stuck", Some(why.as_str())),
    };
    // ALLOC: one answer a run.
    let mut out = String::from("{\"index\":");
    write_str(&mut out, name);
    out.push_str(",\"release\":");
    write_str(&mut out, id);
    out.push_str(",\"ended\":");
    write_str(&mut out, word);
    if let Some(reason) = reason {
        out.push_str(",\"reason\":");
        write_str(&mut out, reason);
    }
    out.push('}');
    (status, out)
}

impl Releases {
    /// Takes a place for `name` among the releases running here.
    fn slot(self: &Arc<Self>, name: &str) -> Result<Slot, RestError> {
        let mut running = self.running.lock().unwrap_or_else(PoisonError::into_inner);
        if running.contains(name) {
            return Err(refuse(
                409,
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!("a release of [{name}] already runs on this node"),
            ));
        }
        if running.len() >= MAX_RUNNING {
            return Err(refuse(
                429,
                "rejected_execution_exception",
                // ALLOC: error path; one message.
                format!("{MAX_RUNNING} releases already run on this node"),
            ));
        }
        // ALLOC: one name a release running.
        running.insert(name.to_owned());
        Ok(Slot {
            service: Arc::clone(self),
            name: name.to_owned(),
        })
    }

    /// Calls `body` with the ports of a release of `name` asking Java at
    /// `origin`. No credentials are sent: a stock cluster running the
    /// security plugin is refused, so this cluster's `all_access` is the
    /// only gate, and its callers' credentials are not Java's to see.
    fn with_ports<R>(
        &self,
        (name, origin): (&str, &str),
        source: &StockSource,
        body: impl FnOnce(&Ports<'_>) -> R,
    ) -> R {
        let upstream = Arc::clone(&self.upstream);
        let java = JavaHttp {
            agent: self.agent.agent(),
            origin,
            name,
            authorization: self.agent.authorization(origin),
            budget: &self.budget,
            secured: Box::new(move || upstream.secured_refused()),
        };
        let here = Here {
            indices: &self.indices,
            settings: &self.settings,
            deletes: &self.deletes,
            source,
            budget: &self.budget,
        };
        let claim = self.upstream.release_claim();
        let waits = self.waits();
        body(&Ports {
            java: &java,
            local: &here,
            store: self.store.as_ref(),
            base: &self.base,
            now: &now_millis,
            claim_millis: u64::try_from(claim.as_millis()).unwrap_or(u64::MAX),
            sleep: &self.sleep,
            waits,
        })
    }

    /// The last steps' waits: before the delete, until route nodes read
    /// the create (their window, and the 60 s an absent name is kept), with
    /// a margin; the fence held at least that, a forwarded write's bound
    /// and a connection's retransmit tail.
    fn waits(&self) -> Waits {
        let millis = |d: Duration| u64::try_from(d.as_millis()).unwrap_or(u64::MAX);
        let seen = millis(self.window).max(ABSENT_KEPT);
        let floor = seen
            .saturating_add(millis(self.upstream.forward_write()))
            .saturating_add(RETRANSMIT_TAIL);
        Waits {
            before_delete: seen.saturating_add(MARGIN),
            fence_hold: millis(self.upstream.release_fence_hold()).max(floor),
        }
    }

    /// Starts the release of `name`, or takes it over. A new release
    /// reads the stock base set now; one recorded reads the base it
    /// recorded, so a base changed or cleared since never strands it.
    fn hold(self: &Arc<Self>, name: &str) -> Result<Job, RestError> {
        let origin = self.upstream.origin().ok_or_else(|| {
            RestError::illegal_argument(
                "serverless.stock.upstream is not set: no release is started or resumed",
            )
        })?;
        let slot = self.slot(name)?;
        let unavailable = |e: String| refuse(503, "unavailable", e);
        let mut scratch = Detached::new(self.budget.clone());
        scratch.reserve(super::source::CONFIG_BYTES)?;
        let held =
            match record::read_held(self.store.as_ref(), &self.base, name).map_err(unavailable)? {
                None => {
                    let stock_base = self.upstream.stock_base().ok_or_else(|| {
                        RestError::illegal_argument(
                            "serverless.stock.base is not set: no release is started",
                        )
                    })?;
                    let source = self.open(&stock_base)?;
                    let id = oss_meta::new_id().map_err(|e| unavailable(e.to_string()))?;
                    let held = self
                        .with_ports((name, &origin), &source, |ports| {
                            runner::start(ports, name, (&self.runner, &id, &stock_base))
                        })
                        .map_err(|why| {
                            oss_obs::info!("release refused", index = name, reason = why.as_str());
                            refuse(400, "illegal_argument_exception", why)
                        })?;
                    oss_obs::info!(
                        "release started",
                        index = name,
                        release = id.as_str(),
                        runner = self.runner.as_str()
                    );
                    return Ok(Job {
                        slot,
                        held,
                        origin,
                        source,
                    });
                }
                Some(found) => found,
            };
        let source = self.open(&held.record.stock_base)?;
        // A release this process ran and no longer runs is resumed at
        // once: no other runner holds its claim, which only ever grows.
        let now = if held.record.runner == self.runner {
            held.record.expires_millis.max(now_millis())
        } else {
            now_millis()
        };
        let until = now.saturating_add(
            u64::try_from(self.upstream.release_claim().as_millis()).unwrap_or(u64::MAX),
        );
        let (id, was) = (held.record.id.clone(), held.record.runner.clone());
        let expires = held.record.expires_millis;
        let held = record::claim(self.store.as_ref(), &self.base, held, &self.runner, now, until)
            .map_err(unavailable)?
            .ok_or_else(|| {
                refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "release [{id}] of [{name}] was run by [{was}] until {expires} and is claimed or moved; ask again once that claim runs out"
                    ),
                )
            })?;
        oss_obs::info!(
            "release taken over",
            index = name,
            release = id.as_str(),
            from = was.as_str(),
            runner = self.runner.as_str(),
            takeovers = held.record.takeovers
        );
        Ok(Job {
            slot,
            held,
            origin,
            source,
        })
    }

    /// The stock base `stock_base`, checked.
    fn open(&self, stock_base: &str) -> Result<StockSource, RestError> {
        StockSource::open(Arc::clone(&self.store), &self.base, stock_base)
            .map_err(RestError::illegal_argument)
    }

    /// Runs `job` to its end, remembering how it ended.
    fn run(&self, job: Job) -> (u16, String) {
        let Job {
            slot,
            held,
            origin,
            source,
        } = job;
        let id = held.record.id.clone();
        let ended = self.with_ports((&slot.name, &origin), &source, |ports| {
            runner::run(ports, held)
        });
        let (status, body) = answer(&slot.name, &id, &ended);
        oss_obs::info!(
            "release ended",
            index = slot.name.as_str(),
            release = id.as_str(),
            answer = body.as_str()
        );
        self.remember(&slot.name, &body);
        (status, body)
    }

    /// Keeps `body` as how the release of `name` ended here.
    fn remember(&self, name: &str, body: &str) {
        let mut ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
        ended.retain(|(n, _)| n != name);
        if ended.len() >= MAX_ENDED {
            ended.pop_front();
        }
        // ALLOC: one entry an ended release, at most MAX_ENDED of one
        // answer each, a reason cut as the record cuts it.
        ended.push_back((name.to_owned(), body.to_owned()));
    }

    fn release(
        self: &Arc<Self>,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let name = req.path_param("index").unwrap_or_default().into_owned();
        check_name(&name, true).map_err(crate::route_util::refused)?;
        if name.starts_with('.') {
            return Err(RestError::illegal_argument(format!(
                "[{name}] is a dot name: it is never released"
            )));
        }
        let wait = waits(req)?;
        let job = self.hold(&name)?;
        if wait {
            let (status, body) = self.run(job);
            return resp.send(status, JSON, body.as_bytes());
        }
        // ALLOC: one answer a start.
        let mut started = String::from("{\"acknowledged\":true,\"index\":");
        write_str(&mut started, &name);
        started.push_str(",\"release\":");
        write_str(&mut started, &job.held.record.id);
        started.push_str(",\"step\":");
        write_str(&mut started, job.held.record.step.name());
        started.push('}');
        let service = Arc::clone(self);
        std::thread::Builder::new()
            .name("oss-release".to_owned())
            .spawn(move || {
                service.run(job);
            })
            .map_err(|e| {
                refuse(
                    503,
                    "unavailable",
                    // ALLOC: error path; one message.
                    format!("the release is recorded but its run did not start ({e}); ask again"),
                )
            })?;
        resp.send(202, JSON, started.as_bytes())
    }

    fn get(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = req.path_param("index").unwrap_or_default().into_owned();
        check_name(&name, true).map_err(crate::route_util::refused)?;
        if let Some(found) = record::read(self.store.as_ref(), &self.base, &name)
            .map_err(|e| refuse(503, "unavailable", e))?
        {
            return resp.send(200, JSON, found.to_json().as_bytes());
        }
        let ended = {
            let ended = self.ended.lock().unwrap_or_else(PoisonError::into_inner);
            ended
                .iter()
                .find(|(n, _)| *n == name)
                .map(|(_, b)| b.clone())
        };
        if let Some(body) = ended {
            return resp.send(200, JSON, body.as_bytes());
        }
        // Another node ran it, or this one restarted: a release that
        // finished leaves its index in the catalog.
        let mut scratch = Detached::new(self.budget.clone());
        match self.indices.held_uuid(&mut scratch, &name)? {
            Some(uuid) if !uuid.is_empty() => {
                // ALLOC: one answer.
                let mut out = String::from("{\"index\":");
                write_str(&mut out, &name);
                out.push_str(",\"ended\":\"in_catalog\",\"uuid\":");
                write_str(&mut out, &uuid);
                out.push('}');
                resp.send(200, JSON, out.as_bytes())
            }
            _ => Err(refuse(
                404,
                "resource_not_found_exception",
                // ALLOC: error path; one message.
                format!("no release of [{name}] is recorded and the catalog holds no such index"),
            )),
        }
    }
}

/// `router` with the release routes over `indices`, releasing into the
/// catalog under `base` in `store` from the stock cluster `upstream`
/// names, for the node `node`.
///
/// # Errors
///
/// A route already registered, or no process nonce drawn.
pub(crate) fn mount(
    router: Router,
    upstream: &Arc<Upstream>,
    (store, base): (&Arc<dyn BlobStore>, &str),
    (indices, settings, deletes): (
        &Arc<IndexService>,
        &Arc<SettingsService>,
        &Arc<DeleteService>,
    ),
    (node, budget, window): (&str, &MemoryBudget, Duration),
) -> Result<Router, crate::assemble::AssembleError> {
    let nonce =
        oss_meta::new_id().map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    let service = Arc::new(Releases {
        upstream: Arc::clone(upstream),
        indices: Arc::clone(indices),
        settings: Arc::clone(settings),
        deletes: Arc::clone(deletes),
        store: Arc::clone(store),
        base: base.to_owned(),
        // ALLOC: once a node.
        runner: format!("{node}/{nonce}"),
        window,
        sleep: |millis| std::thread::sleep(Duration::from_millis(millis)),
        budget: budget.clone(),
        agent: upstream.identity().own(CONNECT, TIMEOUT),
        running: Mutex::default(),
        ended: Mutex::default(),
    });
    routes(router, service).map_err(crate::assemble::AssembleError::Route)
}

fn routes(router: Router, service: Arc<Releases>) -> Result<Router, RouteError> {
    let get = Arc::clone(&service);
    router
        .route(
            Method::Post,
            "/{index}/_serverless/release",
            &["wait_for_completion"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.release(req, resp),
        )?
        .route(
            Method::Get,
            "/{index}/_serverless/release",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| get.get(req, resp),
        )
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;
