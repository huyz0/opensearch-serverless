//! `POST /{index}/_update/{id}` over the shards this node writes: a realtime
//! read, the plan of `oss_coordinator::docs::update`, and one write item that
//! carries the sequence number just read, tried again on a conflict.

use std::io::Write;
use std::sync::Arc;

use oss_coordinator::docs::update::{self, UNASSIGNED_SEQ_NO};
use oss_rest::{
    JSON, Length, Method, Request, Response, RestError, RouteError, Router, write_json_str,
};
use oss_writer::bulk::{
    Action, Bulk, Item, ItemResult, Kind, Op, Purpose, Resolved, doc_status, write_doc,
};
use oss_writer::index::{Expect, MATCH_ANY, VersionType};

use crate::bulk_route::{refresh, waits};
use crate::doc_route::{DocService, now_millis, number};
use crate::get_route::index_not_found;
use crate::id_lanes::IdLanes;
use crate::update_body::read;
use crate::update_decide::{Failure, check, resolve_once};
use crate::writer::{RoleTarget, WriterRole};
use oss_types::stored_scripts::StoredScripts;

/// What an update takes.
const PARAMS: &[&str] = &[
    "refresh",
    "routing",
    "retry_on_conflict",
    "if_seq_no",
    "if_primary_term",
    "require_alias",
    "timeout",
    "wait_for_active_shards",
    "_source",
    "_source_includes",
    "_source_excludes",
    "lang",
];

/// Serves the update API over a [`WriterRole`].
pub struct UpdateService {
    role: Arc<WriterRole>,
    ids: IdLanes,
    scripts: Option<Arc<dyn StoredScripts>>,
    writes: crate::security_audit::writes::Slot,
    auto_create: Option<Arc<crate::doc_route::auto_create::AutoCreate>>,
}

fn rest(f: Failure) -> RestError {
    RestError::exception(f.status, f.error)
}

impl UpdateService {
    /// A service updating through `role`, ids generated from `address`.
    pub fn new(role: Arc<WriterRole>, address: [u8; 6]) -> Self {
        Self {
            role,
            ids: IdLanes::new(address),
            scripts: None,
            writes: crate::security_audit::writes::Slot::default(),
            auto_create: None,
        }
    }

    /// The service a node serves: scripts by id, the write audit, and the
    /// auto-create setting, from `config`.
    #[cfg(all(feature = "reader", feature = "writer"))]
    pub(crate) fn assembled(
        role: &Arc<WriterRole>,
        config: &crate::assemble_config::Config,
        scripts: Arc<dyn StoredScripts>,
    ) -> Arc<Self> {
        let mut service = Self::new(Arc::clone(role), config.address)
            .with_scripts(scripts)
            .with_audit(config.write_audit.clone());
        service.auto_create = Some(Arc::clone(&config.live.auto_create));
        Arc::new(service)
    }

    /// The same, recording the committed write, with the merged document as
    /// stock records it, through the audit log `writes` holds once security
    /// is assembled (docs/adr/0193).
    #[must_use]
    pub fn with_audit(mut self, writes: crate::security_audit::writes::Slot) -> Self {
        self.writes = writes;
        self
    }

    /// The same, resolving a script named by `id` through `scripts`.
    #[must_use]
    pub fn with_scripts(mut self, scripts: Arc<dyn StoredScripts>) -> Self {
        self.scripts = Some(scripts);
        self
    }

    /// The index `name` names once it is made, when `action.auto_create_index`
    /// lets an update make it, as stock does before it looks for the document
    /// (a missing document is then the update's own answer). An alias
    /// requirement, a security identity or a name the setting refuses makes none.
    fn made(
        &self,
        req: &mut Request<'_>,
        name: &str,
        require_alias: bool,
    ) -> Result<Option<oss_writer::bulk::IndexInfo>, RestError> {
        let Some(auto) = self.auto_create.as_ref().filter(|_| !require_alias) else {
            return Ok(None);
        };
        let Some(create) = auto.for_request(req) else {
            return Ok(None);
        };
        match create.create(name) {
            Ok(true) => match self.role.resolve_index(name, Purpose::Write) {
                Ok(index) => Ok(index),
                Err(e) => Err(crate::get_route::lookup_failed(e)),
            },
            Ok(false) => Ok(None),
            Err((status, e)) => Err(RestError::exception(status, e)),
        }
    }

    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let name = req.path_param("index").unwrap_or_default().into_owned();
        let id = req.path_param("id").unwrap_or_default().into_owned();
        let wait_for = waits(req.param("refresh").as_deref());
        let refresh = refresh(req.param("refresh").as_deref())?;
        crate::doc_route::write_params::check_ack(req)?;
        let routing = req.param("routing").map(|v| v.into_owned());
        let retry = number(req, "retry_on_conflict")?.unwrap_or(0);
        let if_seq_no = number(req, "if_seq_no")?.unwrap_or(UNASSIGNED_SEQ_NO);
        let if_primary_term = number(req, "if_primary_term")?.unwrap_or(0);
        let require_alias = req.param("require_alias").is_some_and(|v| v == "true");
        let asked = ["_source", "_source_includes", "_source_excludes"]
            .iter()
            .any(|p| req.param(p).is_some());
        let ask = if asked {
            let (fetch, inc, exc) = crate::get_route::source_params(req);
            Some(crate::get_route::SourceAsk::new(fetch, &inc, &exc)?)
        } else {
            None
        };
        let bytes = DocService::source(req)?;
        let body = read(&bytes, self.scripts.as_deref()).map_err(rest)?;
        let retry = i32::try_from(retry).unwrap_or(i32::MAX);
        check(&body, retry, require_alias).map_err(rest)?;
        // An alias resolves here, once: the read and the write below both
        // act on the index it stands for, whatever the alias says meanwhile.
        let index = match self.role.resolve_index(&name, Purpose::Write) {
            Ok(Some(index)) => index,
            Ok(None) => self
                .made(req, &name, require_alias)?
                .ok_or_else(|| index_not_found(&name))?,
            Err(e) => return Err(crate::get_route::lookup_failed(e)),
        };
        let shard = crate::get_route::shard_of(&index, &id, routing.as_deref())?;
        let plan = crate::security_audit::writes::Plan::of(&self.writes, req.principal());
        let mut last = None;
        for _ in 0..update::attempts(retry) {
            let resolved = resolve_once(
                &self.role,
                &index,
                shard,
                &id,
                &body,
                if_seq_no,
                if_primary_term,
            )
            .map_err(rest)?;
            let (kind, create, source, if_seq_no, if_primary_term) = match resolved {
                Resolved::Noop {
                    version,
                    seq_no,
                    primary_term,
                } => {
                    let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
                    out.write_all(b"{\"_index\":")?;
                    write_json_str(&mut out, &index.name)?;
                    out.write_all(b",\"_id\":")?;
                    write_json_str(&mut out, &id)?;
                    write!(
                        out,
                        ",\"_version\":{version},\"result\":\"noop\",\"_shards\":{{\"total\":0,\"successful\":0,\"failed\":0}},\"_seq_no\":{seq_no},\"_primary_term\":{primary_term}}}"
                    )?;
                    out.flush()?;
                    return out.finish();
                }
                Resolved::Delete {
                    if_seq_no,
                    if_primary_term,
                } => (Kind::Delete, false, Vec::new(), if_seq_no, if_primary_term),
                Resolved::Put {
                    source,
                    create,
                    if_seq_no,
                    if_primary_term,
                } => (Kind::Index, create, source, if_seq_no, if_primary_term),
            };
            // ALLOC: the new source again, once, only when the request asked for `get`.
            let echo = (ask.is_some() && kind == Kind::Index).then(|| source.clone());
            let kept = crate::security_audit::writes::kept(plan.as_ref(), &source);
            let action = Action {
                kind,
                index: Some(index.name.clone()),
                id: Some(id.clone()),
                routing: routing.clone(),
                create,
                expect: Expect {
                    version: MATCH_ANY,
                    version_type: VersionType::Internal,
                    if_seq_no,
                    if_primary_term,
                },
                pipeline: None,
                require_alias: false,
                migration: None,
            };
            let mut target = RoleTarget::new(&self.role);
            let mut ids = self.ids.generator();
            let mut run =
                Bulk::new(&mut target, &mut ids, now_millis(), refresh).with_wait_for(wait_for);
            run.slice(&[Op { action, source }])?;
            let mut items = run.finish()?;
            let Some(item) = items.pop() else {
                return Err(RestError::simple(500, "the write produced no result"));
            };
            if doc_status(&item) == 409 {
                last = Some(item);
                continue;
            }
            if let Some(plan) = &plan {
                plan.record(std::slice::from_ref(&item), kept.as_deref());
            }
            return answer(resp, &item, ask, echo.as_deref());
        }
        match last {
            Some(item) => answer(resp, &item, None, None),
            None => Err(RestError::simple(500, "the update made no attempt")),
        }
    }
}

fn answer(
    resp: &mut Response<'_>,
    item: &Item,
    ask: Option<crate::get_route::SourceAsk>,
    source: Option<&[u8]>,
) -> Result<(), RestError> {
    let mut out = resp.start(doc_status(item), Some(JSON), Length::Chunked, &[])?;
    match (ask, source, &item.result) {
        (Some(ask), Some(source), ItemResult::Written { written, .. }) => {
            // ALLOC: the item's few members; the source goes out below, not here.
            let mut head = Vec::new();
            write_doc(&mut head, item)?;
            head.pop();
            out.write_all(&head)?;
            write!(
                out,
                ",\"get\":{{\"_seq_no\":{},\"_primary_term\":{},\"found\":true",
                written.seq_no, written.primary_term
            )?;
            if ask.fetch {
                out.write_all(b",\"_source\":")?;
                crate::get_route::write_source(&mut out, source, ask)?;
            }
            out.write_all(b"}}")?;
        }
        _ => write_doc(&mut out, item)?,
    }
    out.flush()?;
    out.finish()
}

/// The route of the update API.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<UpdateService>) -> Result<Router, RouteError> {
    router.route(
        Method::Post,
        "/{index}/_update/{id}",
        PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
    )
}
