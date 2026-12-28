//! `/_serverless/migrations/{id}`: starts a migration of a hybrid index, or
//! a subset of it, into another index on the node that writes every source
//! shard, reads its record, and cancels or signals it
//! (docs/specs/index-migration, ADR 0220).
//!
//! The record lives in a register under the cluster's base, so any node
//! reads it. A cancel or a signal reaches the run only on the node running
//! it: elsewhere it is refused, naming that node's role.

mod fields;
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
use crate::writer::migrate::record::{self, Phase, Record};
use crate::writer::migrate::seal;
use crate::writer::migrate::settings::MAX_RUNNING;

use runner::{Control, Job, Leave, Running, Tuning};

/// The most bytes of a start body.
const MAX_BODY_BYTES: usize = 64 << 10;

/// Serves the migration routes over this node's writer.
pub(crate) struct MigrationService {
    role: Arc<WriterRole>,
    aliases: Arc<AliasService>,
    store: Arc<dyn BlobStore>,
    base: String,
    node: String,
    cluster: ClusterFeed,
    /// The migrations running here, by id.
    running: Running,
    /// The source shards being copied here now, across migrations.
    copies: Arc<runner::Copies>,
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
        self.cluster.read().map_err(unavailable)?;
        let values = self.cluster.live().current();
        let max = MAX_RUNNING.get(&*values).unwrap_or(MAX_RUNNING.default());
        let control = Arc::new(Control::new(
            &checked.source.uuid,
            &checked.target_info.uuid,
            checked.wait_for_signal.as_deref(),
        ));
        {
            // Reserved before the record is written, so two starts racing on
            // one index (as source or target) cannot both run.
            let mut running = self.running();
            if i64::try_from(running.len()).unwrap_or(i64::MAX) >= max {
                return Err(refuse(
                    429,
                    "rejected_execution_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "{max} migrations already run on this node ({})",
                        MAX_RUNNING.key()
                    ),
                ));
            }
            if let Some(other) = running.iter().find(|(_, c)| c.overlaps(&control)) {
                return Err(refuse(
                    409,
                    "illegal_state_exception",
                    // ALLOC: error path; one message.
                    format!(
                        "migration [{}] already reads or writes one of these indices",
                        other.0
                    ),
                ));
            }
            running.insert(id.clone(), Arc::clone(&control));
        }
        let leave = Leave {
            running: Arc::clone(&self.running),
            id: id.clone(),
        };
        // Counted once the start is reserved, so a start refused for the
        // running limit or an overlap opens no target shard.
        match start::target_held(&self.role, &checked.target_info) {
            Ok(0) => {}
            Ok(held) => {
                return Err(RestError::illegal_argument(format!(
                    "target [{}] is not empty, it holds {held} documents: a migration copies \
                     into an empty index; delete and create it again, or name another",
                    checked.target
                )));
            }
            Err(e) => return Err(unavailable(e)),
        }
        let record = Record {
            id: id.clone(),
            source: checked.source.name.clone(),
            source_uuid: checked.source.uuid.clone(),
            target: checked.target,
            query: checked.query,
            wait_for_signal: checked.wait_for_signal,
            phase: Phase::Copying,
            reason: None,
            copied: 0,
            tail: 0,
            started_millis: crate::writer::now_millis(),
            node: None,
            seal: None,
        };
        let Some(generation) =
            record::create(&*self.store, &self.base, &record).map_err(unavailable)?
        else {
            return Err(exists(&id));
        };
        // Once the record is this run's, every earlier run into the target
        // is sealed, so one this replaces writes no more into it.
        let seal = match seal::begin(&*self.store, &self.base, &checked.target_info.uuid) {
            Ok(seal) => seal,
            Err(why) => {
                runner::never_ran(&*self.store, &self.base, record, generation, &why);
                return Err(unavailable(why));
            }
        };
        let job = Job {
            role: Arc::clone(&self.role),
            aliases: Arc::clone(&self.aliases),
            store: Arc::clone(&self.store),
            base: self.base.clone(),
            node: self.node.clone(),
            source: checked.source,
            target: checked.target_info,
            matching: checked.matching,
            subset: checked.subset,
            kinds: checked.kinds,
            record: record.clone(),
            generation,
            seal,
            control,
            copies: Arc::clone(&self.copies),
        };
        let tuning = Tuning::of(&*values);
        let spawned = std::thread::Builder::new()
            .name("oss-migration".to_owned())
            .spawn(move || {
                let _leave = leave;
                runner::run(&job, &tuning);
            });
        if let Err(e) = spawned {
            // The closure, and with it the reservation, was dropped.
            let why = e.to_string();
            runner::never_ran(&*self.store, &self.base, record, generation, &why);
            return Err(unavailable(e));
        }
        resp.send(200, JSON, br#"{"accepted":true}"#)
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

    /// Hands `tell` the control of migration `id` when it runs here.
    fn tell(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        tell: impl FnOnce(&Control) -> Result<(), RestError>,
    ) -> Result<(), RestError> {
        let id = Self::id(req)?;
        let control = self.running().get(&id).cloned();
        let Some(control) = control else {
            let record = self.read(&id)?;
            let why = if record.phase.is_final() {
                // ALLOC: error path; one message.
                format!("migration [{id}] already ended: {}", record.phase.name())
            } else {
                // ALLOC: error path; one message.
                format!(
                    "migration [{id}] does not run on this node: send this to the node writing [{}]",
                    record.source
                )
            };
            return Err(refuse(409, "illegal_state_exception", why));
        };
        tell(&control)?;
        resp.send(200, JSON, br#"{"acknowledged":true}"#)
    }

    fn cancel(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        self.tell(req, resp, |c| {
            c.cancel.store(true, Ordering::Release);
            Ok(())
        })
    }

    fn signal(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = req.path_param("name").unwrap_or_default().into_owned();
        start::check_id(&name).map_err(RestError::illegal_argument)?;
        self.tell(req, resp, move |c| {
            if c.signal.as_deref() != Some(name.as_str()) {
                // ALLOC: error path; one message.
                return Err(RestError::illegal_argument(format!(
                    "the migration waits for no signal [{name}]"
                )));
            }
            c.signalled.store(true, Ordering::Release);
            Ok(())
        })
    }
}

/// The migration routes.
///
/// # Errors
///
/// A route registered twice.
fn routes(router: Router, service: Arc<MigrationService>) -> Result<Router, RouteError> {
    let (start, get, cancel, signal) = (
        Arc::clone(&service),
        Arc::clone(&service),
        Arc::clone(&service),
        service,
    );
    router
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
        cluster,
        running: Arc::default(),
        copies: Arc::default(),
    };
    routes(router, Arc::new(service)).map_err(crate::assemble::AssembleError::Route)
}
