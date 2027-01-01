//! `/_plugins/_replication/{index}/_start`, `_status`, `_pause`, `_resume`
//! and `_stop`: follows of a leader index in another deployment's store
//! (ADR 0085 as amended, `docs/specs/replication` AC-10 to AC-12, AC-24).
//!
//! `_start` creates the follower with the leader's shard count and mapping
//! and its write block, writes the follow's registry entry and then its
//! record, and copies each shard once on a thread of its own. `_status`
//! reads the record. `_stop` writes the record stopped, moves each follower
//! manifest so no copy step lands after it, raises each shard head past
//! the manifest's term, and lifts the block.

mod bootstrap;
mod carry;
mod mark;
mod move_names;
mod move_record;
mod move_record_route;
mod move_warnings;
mod moving;
mod moving_ends;
mod pause;
mod retire;
mod retire_carried;
mod retire_job;
mod retire_pass;
pub(crate) mod settings;
mod start;
mod stop;
mod stream;

use std::sync::{Arc, OnceLock};

use oss_blob::state::StateStore;
use oss_blob::{BlobStore, SourceRoots};
use oss_mem::MemoryBudget;
use oss_meta::DescriptorStore;
use oss_rest::{Exception, JSON, Method, Request, Response, RestError, RouteError, Router};
use oss_types::settings::Live;

use crate::cluster_live::ClusterFeed;
use crate::index_route::IndexService;
use crate::settings_route::SettingsService;
use crate::stock_s3::SourceS3;
use crate::writer::migrate::bucket;
use crate::writer::migrate::follow::{self, Follow, State};

/// Serves the follow routes.
pub(crate) struct ReplicationService {
    /// `serverless.replication.enabled`.
    enabled: bool,
    store: Arc<dyn BlobStore>,
    /// The shards' registers: commit manifests and heads.
    shards: Arc<dyn StateStore>,
    base: String,
    /// The cluster settings, where the remotes are.
    cluster: ClusterFeed,
    /// Where a remote may be read from.
    roots: SourceRoots,
    /// This node's S3 endpoint and credentials, for an `s3` remote.
    s3: Option<SourceS3>,
    indices: Arc<IndexService>,
    /// Drops a move's copy when the move is called off.
    deletes: Arc<crate::index_delete::DeleteService>,
    descriptors: DescriptorStore,
    /// Lifts the follower's block at `_stop`.
    settings: Arc<SettingsService>,
    /// Where a copy's buffers are reserved.
    budget: MemoryBudget,
    /// Told of each landed step and each ended follow, for its janitor.
    role: Arc<crate::writer::WriterRole>,
    /// The registry's bucket count, read once.
    buckets: OnceLock<u32>,
    /// This node's id, as the live members name it.
    node: String,
    /// This node's process, its lease's ephemeral id.
    ephemeral: String,
    /// The live members, which choose each registry bucket's server.
    fleet: Option<Arc<crate::writer::LiveLeases>>,
    /// The follows this node serves and their schedule.
    stream: Arc<stream::Stream>,
    /// The followers whose first copy runs in this process.
    first_copies: std::sync::Mutex<std::collections::BTreeSet<String>>,
    /// The slot map, which says which names move to this cluster.
    live: Arc<crate::settings::clusters_live::LiveClusters>,
    /// The automatic retire of moved copies.
    retire_job: Arc<retire_job::Job>,
}

fn refuse(status: u16, kind: &'static str, reason: impl Into<String>) -> RestError {
    RestError::exception(status, Exception::new(kind, reason.into()))
}

fn unavailable(e: impl std::fmt::Display) -> RestError {
    refuse(503, "unavailable", e.to_string())
}

/// The status of a name no running follow names, as the stock plugin says it.
const NOT_IN_PROGRESS: &str = "REPLICATION NOT IN PROGRESS";

/// No follow into `index`.
fn not_following(index: &str) -> RestError {
    refuse(
        404,
        "resource_not_found_exception",
        // ALLOC: error path; one message.
        format!("no replication into [{index}] is in progress"),
    )
}

impl ReplicationService {
    fn enabled(&self) -> Result<(), RestError> {
        if self.enabled {
            return Ok(());
        }
        Err(refuse(
            403,
            "security_exception",
            "cross-cluster replication is off on this node (serverless.replication.enabled)",
        ))
    }

    /// The follower the path names, a valid index name.
    fn follower(req: &Request<'_>) -> Result<String, RestError> {
        // ALLOC: one name a request.
        let index = req.path_param("index").unwrap_or_default().into_owned();
        oss_coordinator::indices::admin::check_name(&index, true)
            .map_err(|r| refuse(r.status, r.kind, r.reason))?;
        Ok(index)
    }

    fn bucket_count(&self) -> Result<u32, String> {
        if let Some(count) = self.buckets.get() {
            return Ok(*count);
        }
        let count = bucket::count(&*self.store, &bucket::replications(&self.base))?;
        Ok(*self.buckets.get_or_init(|| count))
    }

    /// `GET /_plugins/_replication/{index}/_status`: one GET.
    fn status(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        self.enabled()?;
        let index = Self::follower(req)?;
        let Some((record, _)) =
            follow::read(&*self.store, &self.base, &index).map_err(unavailable)?
        else {
            return resp.send(200, JSON, br#"{"status":"REPLICATION NOT IN PROGRESS"}"#);
        };
        resp.send(200, JSON, status_body(&record).as_bytes())
    }
}

/// `_status`'s answer for `record`, in the stock plugin's shape.
fn status_body(record: &Follow) -> String {
    use oss_doc::mapping::json::write_str;
    let status = match record.state {
        State::Bootstrapping => "BOOTSTRAPPING",
        State::Syncing => "SYNCING",
        // The stock plugin forgets a stopped follow.
        State::Stopped => NOT_IN_PROGRESS,
        State::Failed => "FAILED",
        State::Paused => "PAUSED",
    };
    // ALLOC: one answer a request, bounded by the record's.
    let mut out = String::from("{\"status\":");
    write_str(&mut out, status);
    out.push_str(",\"leader_alias\":");
    write_str(&mut out, &record.leader_alias);
    out.push_str(",\"leader_index\":");
    write_str(&mut out, &record.leader_index);
    out.push_str(",\"follower_index\":");
    write_str(&mut out, &record.follower);
    if let Some(reason) = &record.reason {
        out.push_str(",\"reason\":");
        write_str(&mut out, reason);
    }
    out.push('}');
    out
}

/// Mounts the follow routes on `router`.
///
/// # Errors
///
/// The store refusing the base, or a route registered twice.
pub(crate) fn mount(
    router: Router,
    config: &crate::assemble::Config,
    store: &Arc<dyn BlobStore>,
    (indices, settings, deletes, budget, role): (
        &Arc<IndexService>,
        &Arc<SettingsService>,
        &Arc<crate::index_delete::DeleteService>,
        &MemoryBudget,
        &Arc<crate::writer::WriterRole>,
    ),
) -> Result<Router, crate::assemble::AssembleError> {
    let failed = |e: &dyn std::fmt::Display| crate::assemble::AssembleError::Store(e.to_string());
    let cluster = ClusterFeed::new(
        &config.registers,
        Arc::clone(store),
        &config.base,
        Arc::new(Live::new()),
    )
    .map_err(|e| failed(&e))?;
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| failed(&e))?;
    let service = Arc::new(ReplicationService {
        enabled: config.replication,
        store: Arc::clone(store),
        shards: config.registers.shard_state(store),
        base: config.base.clone(),
        cluster,
        roots: SourceRoots::parse(
            &config.replication_remote_roots.0,
            &config.replication_remote_roots.1,
        ),
        s3: config.stock_s3.clone(),
        indices: Arc::clone(indices),
        deletes: Arc::clone(deletes),
        descriptors,
        settings: Arc::clone(settings),
        budget: budget.clone(),
        role: Arc::clone(role),
        buckets: OnceLock::new(),
        node: config.node_id.clone(),
        ephemeral: config.ephemeral_id.clone(),
        fleet: config.fleet.clone(),
        stream: Arc::default(),
        first_copies: std::sync::Mutex::default(),
        live: Arc::clone(&config.live.clusters),
        retire_job: Arc::default(),
    });
    retire_job::start(&service);
    config
        .live
        .move_warnings
        .set(Arc::new(move_warnings::MoveWarnings::new(Arc::clone(
            &service,
        ))));
    if service.enabled {
        stream::start(&service);
    }
    routes(router, service).map_err(crate::assemble::AssembleError::Route)
}

fn routes(router: Router, service: Arc<ReplicationService>) -> Result<Router, RouteError> {
    let (start, status) = (Arc::clone(&service), Arc::clone(&service));
    let (pause, resume, stop) = (
        Arc::clone(&service),
        Arc::clone(&service),
        Arc::clone(&service),
    );
    let (follow_move, land) = (Arc::clone(&service), Arc::clone(&service));
    let (followed, drop) = (Arc::clone(&service), Arc::clone(&service));
    let (take_move, step_move) = (Arc::clone(&service), Arc::clone(&service));
    let (read_moves, acknowledge) = (Arc::clone(&service), Arc::clone(&service));
    let post_names = Arc::clone(&service);
    let carry = Arc::clone(&service);
    let retire = service;
    router
        .route(
            Method::Post,
            "/_serverless/slot_moves/_record",
            move_record_route::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| take_move.take_move(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/slot_moves/_record/_step",
            move_record_route::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| step_move.step_move(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/slot_moves/_carry",
            carry::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| carry.carry(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/slot_moves/_record/_names",
            &["id", "run", "part", "last"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| post_names.post_names(req, resp),
        )?
        .route(
            Method::Post,
            move_record::ACKNOWLEDGE,
            move_record_route::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                acknowledge.acknowledge(req, resp)
            },
        )?
        .route(
            Method::Get,
            "/_serverless/slot_moves/_record",
            move_record_route::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| read_moves.read_moves(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/slot_moves/_retire",
            &moving::PARAMS[..1],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| retire.retire(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/slot_moves/_follow",
            moving::PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                follow_move.follow_move(req, resp)
            },
        )?
        .route(
            Method::Post,
            "/_serverless/slot_moves/_land",
            &moving::PARAMS[..1],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| land.land(req, resp),
        )?
        .route(
            Method::Get,
            "/_serverless/slot_moves/_follow",
            &moving::PARAMS[..1],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| followed.followed(req, resp),
        )?
        .route(
            Method::Post,
            "/_serverless/slot_moves/_drop",
            &moving::PARAMS[..1],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| drop.drop_copy(req, resp),
        )?
        .route(
            Method::Put,
            "/_plugins/_replication/{index}/_start",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| start.start(req, resp),
        )?
        .route(
            Method::Get,
            "/_plugins/_replication/{index}/_status",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| status.status(req, resp),
        )?
        .route(
            Method::Post,
            "/_plugins/_replication/{index}/_pause",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| pause.pause(req, resp),
        )?
        .route(
            Method::Post,
            "/_plugins/_replication/{index}/_resume",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| resume.resume(req, resp),
        )?
        .route(
            Method::Post,
            "/_plugins/_replication/{index}/_stop",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| stop.stop(req, resp),
        )
}
