//! `/_serverless/migrations/{id}`: starts a migration of a hybrid index, or
//! a subset of it, into another index on the node that writes every source
//! shard, reads its record, and cancels or signals it
//! (docs/specs/index-migration, ADR 0220).
//!
//! The record lives in a register under the cluster's base, so any node
//! reads it. A cancel or a signal reaches the run only on the node running
//! it: elsewhere it is refused, naming that node's role.

mod fields;
mod launch;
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
        self.launch(&id, checked, None, resp)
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
    let (start, get, cancel, signal, resume) = (
        Arc::clone(&service),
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
    };
    routes(router, Arc::new(service)).map_err(crate::assemble::AssembleError::Route)
}
