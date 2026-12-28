//! The single-document write APIs over the shards this node writes: each
//! request is one item run through the bulk machinery, so planning, version
//! rules, the write log and shard routing are the `_bulk` path's.

pub mod auto_create;
pub mod auto_create_gate;
pub mod scratch;
pub(crate) mod write_params;

use std::io::Write;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};
use oss_writer::bulk::{Action, Bulk, Kind, Op, doc_status, write_doc};
use oss_writer::index::{Expect, MATCH_ANY, VersionType};

use crate::bulk_route::{refresh, waits};
use crate::id_lanes::IdLanes;
use crate::ingest_run::IngestPipelines;
use crate::writer::{RoleTarget, WriterRole};

/// What an index or create request takes.
const WRITE_PARAMS: &[&str] = &[
    "refresh",
    "routing",
    "op_type",
    "version",
    "version_type",
    "if_seq_no",
    "if_primary_term",
    "pipeline",
    "require_alias",
    "timeout",
    "wait_for_active_shards",
];

/// What a delete takes.
const DELETE_PARAMS: &[&str] = &[
    "refresh",
    "routing",
    "version",
    "version_type",
    "if_seq_no",
    "if_primary_term",
    "timeout",
    "wait_for_active_shards",
];

/// `if_seq_no` when a request sets none.
const UNASSIGNED: i64 = -2;

/// Serves the document write APIs over a [`WriterRole`].
pub struct DocService {
    role: Arc<WriterRole>,
    ids: IdLanes,
    ingest: Option<Arc<IngestPipelines>>,
    writes: crate::security_audit::writes::Slot,
    auto_create: Option<Arc<crate::doc_route::auto_create::AutoCreate>>,
}

pub(crate) fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// A numeric parameter, or the failure OpenSearch answers a bad one with.
pub(crate) fn number(req: &Request<'_>, name: &str) -> Result<Option<i64>, RestError> {
    match req.param(name) {
        None => Ok(None),
        Some(text) => text.parse::<i64>().map(Some).map_err(|_| {
            // ALLOC: error path; one message.
            RestError::illegal_argument(format!(
                "Failed to parse int parameter [{name}] with value [{text}]"
            ))
        }),
    }
}

/// The concurrency conditions a request sets.
fn expect(req: &Request<'_>) -> Result<Expect, RestError> {
    let version_type = match req.param("version_type") {
        None => VersionType::Internal,
        Some(text) => VersionType::parse(&text).ok_or_else(|| {
            // ALLOC: error path; one message.
            RestError::illegal_argument(format!("No version type match [{text}]"))
        })?,
    };
    Ok(Expect {
        version: number(req, "version")?.unwrap_or(MATCH_ANY),
        version_type,
        if_seq_no: number(req, "if_seq_no")?.unwrap_or(UNASSIGNED),
        if_primary_term: number(req, "if_primary_term")?.unwrap_or(0),
    })
}

/// The document write service of an assembled node: its audit sink and its
/// auto-create setting are the node's.
#[cfg(all(feature = "reader", feature = "writer"))]
pub(crate) fn assembled(
    role: &Arc<WriterRole>,
    config: &crate::assemble_config::Config,
    ingest: Option<Arc<IngestPipelines>>,
) -> Arc<DocService> {
    let docs = DocService::new(Arc::clone(role), config.address).with_ingest(ingest);
    Arc::new(
        docs.with_audit(config.write_audit.clone())
            .with_auto_create(Arc::clone(&config.live.auto_create)),
    )
}

impl DocService {
    /// A service applying writes to `role`, ids generated from `address`.
    pub fn new(role: Arc<WriterRole>, address: [u8; 6]) -> Self {
        Self {
            role,
            ids: IdLanes::new(address),
            ingest: None,
            writes: crate::security_audit::writes::Slot::default(),
            auto_create: None,
        }
    }

    /// The same service running the pipeline a request names, from `ingest`
    /// when there is one.
    #[must_use]
    pub fn with_ingest(mut self, ingest: Option<Arc<IngestPipelines>>) -> Self {
        self.ingest = ingest;
        self
    }

    /// The same, making an index a write names that is not there, as the
    /// setting `auto` follows allows.
    #[must_use]
    pub fn with_auto_create(
        mut self,
        auto: Arc<crate::doc_route::auto_create::AutoCreate>,
    ) -> Self {
        self.auto_create = Some(auto);
        self
    }

    /// The same, recording the committed write through the audit log
    /// `writes` holds once security is assembled (docs/adr/0193).
    #[must_use]
    pub fn with_audit(mut self, writes: crate::security_audit::writes::Slot) -> Self {
        self.writes = writes;
        self
    }

    /// The request's body, held whole and charged to the request-body pool.
    pub(crate) fn source(req: &mut Request<'_>) -> Result<Vec<u8>, RestError> {
        let declared = req
            .body()
            .declared_length()
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0);
        req.body().reserve(declared)?;
        // ALLOC: the document, charged to the request-body pool above and as it grows.
        let mut source = Vec::with_capacity(declared);
        while let Some(chunk) = req.body().next_chunk()? {
            source.extend_from_slice(chunk);
            let read = chunk.len();
            if source.len() > declared {
                req.body().reserve(read)?;
            }
        }
        if source.is_empty() {
            return Err(RestError::illegal_argument("request body is required"));
        }
        Ok(source)
    }

    /// Handles one document write of `kind`.
    fn handle(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        kind: Kind,
    ) -> Result<(), RestError> {
        let wait_for = waits(req.param("refresh").as_deref());
        let refresh = refresh(req.param("refresh").as_deref())?;
        crate::doc_route::write_params::check_ack(req)?;
        let create = match kind {
            Kind::Create | Kind::Index => op_type(kind, req.param("op_type").as_deref())?,
            Kind::Delete | Kind::Update => false,
        };
        let action = Action {
            kind,
            index: req.path_param("index").map(|i| i.into_owned()),
            id: req.path_param("id").map(|i| i.into_owned()),
            routing: req.param("routing").map(|v| v.into_owned()),
            create,
            expect: expect(req)?,
            pipeline: req.param("pipeline").map(|v| v.into_owned()),
            require_alias: req.param("require_alias").is_some_and(|v| v == "true"),
            migration: None,
        };
        let source = if kind == Kind::Delete {
            Vec::new()
        } else {
            Self::source(req)?
        };
        let plan = crate::security_audit::writes::Plan::of(&self.writes, req.principal());
        // The document as sent: an ingest pipeline may change what is stored.
        let kept = crate::security_audit::writes::kept(plan.as_ref(), &source);
        let auto = self.auto_create.as_ref().and_then(|a| a.for_request(req));
        let mut target = RoleTarget::new(&self.role).with_auto_create(auto.as_ref());
        let mut ids = self.ids.generator();
        // The index's own default or final pipeline may run whatever the
        // request names, so with pipelines on a write that is not a delete
        // holds the run's buffers, as a bulk does.
        let mut pipelines = match (&self.ingest, kind != Kind::Delete) {
            (Some(set), true) => Some(set.run_in(req.body().budget())),
            _ => None,
        };
        let mut run =
            Bulk::new(&mut target, &mut ids, now_millis(), refresh).with_wait_for(wait_for);
        if let Some(pipelines) = pipelines.as_mut() {
            run = run.with_ingest(pipelines);
        }
        run.slice(&[Op { action, source }])?;
        let items = run.finish()?;
        if let Some(plan) = &plan {
            plan.record(&items, kept.as_deref());
        }
        let Some(item) = items.first() else {
            return Err(RestError::simple(500, "the write produced no result"));
        };
        let status = doc_status(item);
        let retry_after = (status == 429)
            .then(|| self.role.retry_after_secs())
            .flatten()
            .map(|secs| secs.to_string());
        let headers: Vec<(&str, &str)> = retry_after
            .iter()
            .map(|secs| ("retry-after", secs.as_str()))
            .collect();
        let mut out = resp.start(status, Some(JSON), Length::Chunked, &headers)?;
        write_doc(&mut out, item)?;
        out.flush()?;
        out.finish()
    }
}

/// The routes of the document write APIs.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<DocService>) -> Result<Router, RouteError> {
    let mut router = router;
    let table: [(Method, &str, Kind, &[&str]); 6] = [
        (Method::Put, "/{index}/_doc/{id}", Kind::Index, WRITE_PARAMS),
        (
            Method::Post,
            "/{index}/_doc/{id}",
            Kind::Index,
            WRITE_PARAMS,
        ),
        (Method::Post, "/{index}/_doc", Kind::Index, WRITE_PARAMS),
        (
            Method::Put,
            "/{index}/_create/{id}",
            Kind::Create,
            WRITE_PARAMS,
        ),
        (
            Method::Post,
            "/{index}/_create/{id}",
            Kind::Create,
            WRITE_PARAMS,
        ),
        (
            Method::Delete,
            "/{index}/_doc/{id}",
            Kind::Delete,
            DELETE_PARAMS,
        ),
    ];
    for (method, path, kind, params) in table {
        let service = Arc::clone(&service);
        router = router.route(
            method,
            path,
            params,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp, kind),
        )?;
    }
    Ok(router)
}

/// Whether a write of `kind` creates, by its `op_type` parameter, read as
/// `IndexRequest.opType(String)` reads it: either case of `create` or
/// `index`; a `_create` takes only `create`. Anything else is a 400, never
/// a silent overwrite.
fn op_type(kind: Kind, value: Option<&str>) -> Result<bool, RestError> {
    let Some(value) = value else {
        return Ok(kind == Kind::Create);
    };
    let create = value.eq_ignore_ascii_case("create");
    if kind == Kind::Create && !create {
        // ALLOC: error path; one message.
        return Err(RestError::illegal_argument(format!(
            "opType must be 'create', found: [{value}]"
        )));
    }
    if !create && !value.eq_ignore_ascii_case("index") {
        // ALLOC: error path; one message.
        return Err(RestError::illegal_argument(format!(
            "opType must be 'create' or 'index', found: [{value}]"
        )));
    }
    Ok(create)
}
