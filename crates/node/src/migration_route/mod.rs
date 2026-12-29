//! `/_serverless/migrations/{id}`: starts a migration of a hybrid index, or
//! a subset of it, into another index on the node that writes every source
//! shard, reads its record, and cancels or signals it
//! (docs/specs/index-migration, ADR 0220).
//!
//! The record lives in a register under the cluster's base, so any node
//! reads it. A cancel or a signal is written into the record on any node,
//! and the node running the migration is told.

mod adopt;
mod dequeue;
mod ended;
mod enqueue;
mod fields;
mod launch;
mod list;
mod queue;
mod runner;
mod start;

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError};

use oss_blob::BlobStore;
use oss_rest::{Exception, JSON, Method, Request, Response, RestError, RouteError, Router};
use oss_types::settings::Live;

use crate::alias_route::AliasService;
use crate::cluster_live::ClusterFeed;
use crate::route_util::read_body;
use crate::writer::WriterRole;
use crate::writer::migrate::bucket;
use crate::writer::migrate::record::{self, Record};

use runner::{Control, Running};

/// The most bytes of a start body.
const MAX_BODY_BYTES: usize = 64 << 10;

/// Serves the migration routes over this node's writer.
pub(crate) struct MigrationService {
    role: Arc<WriterRole>,
    aliases: Arc<AliasService>,
    store: Arc<dyn BlobStore>,
    base: String,
    node: String,
    /// This process's ephemeral id, which its lease names.
    ephemeral: String,
    /// The live members as the lease thread last saw them.
    fleet: Option<Arc<crate::writer::LiveLeases>>,
    cluster: ClusterFeed,
    /// The migrations running here, by id.
    running: Running,
    /// The source shards being copied here now, across migrations.
    copies: Arc<runner::Copies>,
    /// The cluster's registry bucket count, read once.
    buckets: std::sync::OnceLock<u32>,
    /// Failed runs this node resumes on its own once due.
    soon: Arc<adopt::Soon>,
    /// Starts waiting here for a free slot.
    queue: Arc<queue::Queue>,
}

fn refuse(status: u16, kind: &'static str, reason: impl Into<String>) -> RestError {
    RestError::exception(status, Exception::new(kind, reason.into()))
}

fn exists(id: &str) -> RestError {
    // ALLOC: error path; one message.
    refuse(
        409,
        "resource_already_exists_exception",
        format!("migration [{id}] already exists"),
    )
}

fn unavailable(e: impl std::fmt::Display) -> RestError {
    refuse(503, "unavailable", e.to_string())
}

impl MigrationService {
    fn running(&self) -> std::sync::MutexGuard<'_, HashMap<String, Arc<Control>>> {
        self.running.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The cluster's registry bucket count: one GET the first time.
    /// The migrations' registry root.
    fn registry(&self) -> String {
        bucket::migrations(&self.base)
    }

    fn bucket_count(&self) -> Result<u32, RestError> {
        if let Some(count) = self.buckets.get() {
            return Ok(*count);
        }
        let count = bucket::count(&*self.store, &self.registry()).map_err(unavailable)?;
        Ok(*self.buckets.get_or_init(|| count))
    }

    fn id(req: &Request<'_>) -> Result<String, RestError> {
        let id = req.path_param("id").unwrap_or_default();
        start::check_id(&id).map_err(RestError::illegal_argument)?;
        Ok(id.into_owned())
    }

    fn start(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let id = Self::id(req)?;
        let body = read_body(req, MAX_BODY_BYTES, "the body is larger than 64 KiB")?;
        // One GET, so a repeated start answers 409 whatever its body.
        if record::read(&*self.store, &self.base, &id)
            .map_err(unavailable)?
            .is_some()
        {
            return Err(exists(&id));
        }
        let checked =
            start::check(&self.role, &self.aliases, &body).map_err(RestError::illegal_argument)?;
        let launched = self.launch(&id, checked, launch::Prior::New, launch::Resume::Asked)?;
        let body: &[u8] = match launched {
            launch::Launched::Running => br#"{"accepted":true}"#,
            launch::Launched::Queued => br#"{"accepted":true,"queued":true}"#,
        };
        resp.send(200, JSON, body)
    }

    fn read(&self, id: &str) -> Result<Record, RestError> {
        let (record, _) = record::read(&*self.store, &self.base, id)
            .map_err(unavailable)?
            .ok_or_else(|| {
                // ALLOC: error path; one message.
                refuse(
                    404,
                    "resource_not_found_exception",
                    format!("migration [{id}] missing"),
                )
            })?;
        Ok(record)
    }

    fn get(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let id = Self::id(req)?;
        let record = self.read(&id)?;
        resp.send(200, JSON, record.to_json().as_bytes())
    }

    /// Writes `ask` into migration `id`'s record, on whichever node, then
    /// tells its run: directly when it runs here, else by a nudge to the
    /// node the record names (best effort: the run also reads its record
    /// after every shard it copies). A cancel of a run whose process no
    /// live lease names moves the record to `cancelled` at once, as nothing
    /// will read it.
    fn tell(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        ask: &Ask,
    ) -> Result<(), RestError> {
        let id = Self::id(req)?;
        let mut written = None;
        for _ in 0..TELL_TRIES {
            let (mut record, at) = record::read(&*self.store, &self.base, &id)
                .map_err(unavailable)?
                .ok_or_else(|| {
                    // ALLOC: error path; one message.
                    refuse(
                        404,
                        "resource_not_found_exception",
                        format!("migration [{id}] missing"),
                    )
                })?;
            // A failed run waiting to be resumed on its own runs nowhere: a
            // cancel ends it at once.
            // Nor does a start queued for a free slot: the record's swap
            // decides between a cancel and the slot.
            let queued = record.queued && record.phase == record::Phase::Copying;
            let waiting =
                (record.retry_at_millis.is_some() || queued) && matches!(ask, Ask::Cancel);
            if record.phase.is_final() && !waiting {
                // ALLOC: error path; one message.
                return Err(refuse(
                    409,
                    "illegal_state_exception",
                    format!("migration [{id}] already ended: {}", record.phase.name()),
                ));
            }
            if !waiting {
                self.reachable(&record)?;
            }
            let changed = match ask {
                Ask::Cancel => {
                    let ended = waiting || self.ended_here(&id, &record);
                    record.retry_at_millis = None;
                    if ended {
                        record.queued = false;
                    }
                    let changed = !record.cancel_requested || ended;
                    record.cancel_requested = true;
                    if ended {
                        record.phase = record::Phase::Cancelled;
                    }
                    changed
                }
                Ask::Signal(name) => {
                    if record.wait_for_signal.as_deref() != Some(name.as_str()) {
                        // ALLOC: error path; one message.
                        return Err(RestError::illegal_argument(format!(
                            "the migration waits for no signal [{name}]"
                        )));
                    }
                    let had = record.signals.iter().any(|s| s == name);
                    if !had {
                        // ALLOC: one name, the one signal the record waits for.
                        record.signals.push(name.clone());
                    }
                    !had
                }
            };
            // An ask the record already holds is not written again: its
            // run is only told once more.
            if !changed
                || record::swap(&*self.store, &self.base, at, &record)
                    .map_err(unavailable)?
                    .is_some()
            {
                written = Some(record);
                break;
            }
        }
        let Some(record) = written else {
            return Err(refuse(
                409,
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!("migration [{id}] kept changing: try again"),
            ));
        };
        if record.phase.is_final() {
            let buckets = self.bucket_count()?;
            ended::mark_final(&*self.store, (&self.base, buckets), &record);
        }
        let queued_here = self.queue.holds(&id);
        if record.phase.is_final() && queued_here {
            self.queue.remove(&id);
        }
        let control = self.running().get(&id).cloned();
        if let Some(control) = control {
            // The record was just read and written here: the run is told
            // directly, and its next record write takes the new record.
            match ask {
                Ask::Cancel => control.cancel.store(true, Ordering::Release),
                Ask::Signal(_) => control.signalled.store(true, Ordering::Release),
            }
        } else if let Some(node) = record.node.as_deref().filter(|n| {
            // A queued start ended here is dropped from its node's queue.
            *n != self.node && (!record.phase.is_final() || matches!(ask, Ask::Cancel))
        }) && let Err(e) = self.role.migration_nudge_remote(node, &id)
        {
            oss_obs::warn!(
                "migration run not nudged",
                id = id.as_str(),
                node = node,
                reason = e.as_str()
            );
        }
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    /// Whether migration `id`'s run, which `record` says ran in this very
    /// process, has ended without writing its end: it is not in the
    /// running set, which a run enters before its record is made and leaves
    /// only after its last write. A run elsewhere is never judged from
    /// here, where a view of the live members may be stale.
    fn ended_here(&self, id: &str, record: &Record) -> bool {
        record.node.as_deref() == Some(self.node.as_str())
            && record.ephemeral.as_deref() == Some(self.ephemeral.as_str())
            && !self.running().contains_key(id)
    }

    /// Refuses an ask for a run on a node of an older build, which takes no
    /// nudge and does not read an ask from its record.
    fn reachable(&self, record: &Record) -> Result<(), RestError> {
        let Some(node) = record.node.as_deref().filter(|n| *n != self.node) else {
            return Ok(());
        };
        let live = self.fleet.as_ref().map(|f| f.get()).unwrap_or_default();
        match live.iter().find(|l| l.node_id == node) {
            Some(lease) if !crate::read_forward::same_build(lease) => Err(refuse(
                409,
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!(
                    "migration [{}] runs on [{node}], an older build: send this to that node",
                    record.id
                ),
            )),
            _ => Ok(()),
        }
    }

    fn cancel(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        self.tell(req, resp, &Ask::Cancel)
    }

    fn signal(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = req.path_param("name").unwrap_or_default().into_owned();
        start::check_id(&name).map_err(RestError::illegal_argument)?;
        self.tell(req, resp, &Ask::Signal(name))
    }
}

/// What a cancel or a signal writes into a record.
enum Ask {
    Cancel,
    Signal(String),
}

/// Times a cancel or a signal is written again on a record that moved.
const TELL_TRIES: u32 = 4;

/// The migration routes.
///
/// # Errors
///
/// A route registered twice.
fn routes(router: Router, service: Arc<MigrationService>) -> Result<Router, RouteError> {
    let (registry, start, get, cancel, signal, resume) = (
        Arc::clone(&service),
        Arc::clone(&service),
        Arc::clone(&service),
        Arc::clone(&service),
        Arc::clone(&service),
        service,
    );
    router
        .route(
            Method::Get,
            "/_serverless/migrations",
            list::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| registry.page(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/migrations/{id}",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| start.start(req, resp),
        )?
        .route(
            Method::Get,
            "/_serverless/migrations/{id}",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| get.get(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/migrations/{id}/_cancel",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| cancel.cancel(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/migrations/{id}/_resume",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| resume.resume(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/migrations/{id}/_signal/{name}",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| signal.signal(req, resp),
        )
}

/// Mounts the migration routes on `router` for `role`, moving aliases
/// through `aliases`.
///
/// # Errors
///
/// The store refusing the base, or a route registered twice.
pub(crate) fn mount(
    router: Router,
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    role: &Arc<WriterRole>,
    aliases: &Arc<AliasService>,
) -> Result<Router, crate::assemble::AssembleError> {
    let cluster = ClusterFeed::new(
        &config.registers,
        Arc::clone(store),
        &config.base,
        Arc::new(Live::new()),
    )
    .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    let service = MigrationService {
        role: Arc::clone(role),
        aliases: Arc::clone(aliases),
        store: Arc::clone(store),
        base: config.base.clone(),
        node: config.node_id.clone(),
        ephemeral: config.ephemeral_id.clone(),
        fleet: config.fleet.clone(),
        cluster,
        running: Arc::default(),
        copies: Arc::default(),
        buckets: std::sync::OnceLock::new(),
        soon: Arc::default(),
        queue: Arc::default(),
    };
    let service = Arc::new(service);
    let weak = Arc::downgrade(&service);
    role.migration_nudges().set_adopt(Box::new(move |id: &str| {
        weak.upgrade()
            .ok_or_else(|| "the migration routes are gone".to_owned())?
            .adopt(id)
    }));
    let weak = Arc::downgrade(&service);
    role.migration_nudges()
        .set_unqueue(Box::new(move |id: &str| {
            if let Some(service) = weak.upgrade() {
                service.forget_queued(id);
            }
        }));
    adopt::watch(&service);
    routes(router, service).map_err(crate::assemble::AssembleError::Route)
}
