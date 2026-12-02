//! `POST /_serverless/split/{index}/{unit}`: splits a unit of an adaptive
//! index into two halves on this node, which then writes them (ADR 0110).
//! The answer names the retired unit and the halves. Refused while
//! `serverless.split.enabled` is off in the cluster register.

use std::io::Write;
use std::sync::Arc;

use oss_rest::{Exception, JSON, Length, Method, Request, Response, RestError, RouteError, Router};

use oss_types::settings::{BoolSetting, Live, Scope, Setting};

use crate::cluster_live::ClusterFeed;
use crate::get_route::index_not_found;
use crate::writer::{SplitContext, WriterRole};

/// `serverless.split.enabled`: whether units of adaptive indexes may split
/// in this cluster. Default `false`: a split holds the unit's writes while
/// it switches, cannot be undone, and a fleet that still runs Java writers
/// does not fence it. Dynamic, read from the cluster register at each split.
pub const SPLIT_ENABLED: BoolSetting = BoolSetting::new(
    "serverless.split.enabled",
    false,
    Scope::Node,
    "Allow units of adaptive indexes to split into halves.",
)
.dynamic();

/// Every setting this module defines, for the node's registry.
pub static SETTINGS: &[&Setting] = &[SPLIT_ENABLED.setting()];

/// Serves splits over a [`WriterRole`].
pub struct SplitService {
    role: Arc<WriterRole>,
    ctx: SplitContext,
    cluster: ClusterFeed,
}

impl SplitService {
    /// A service splitting units `role` writes through `ctx`, allowed by
    /// the cluster register `cluster` reads.
    pub fn new(role: Arc<WriterRole>, ctx: SplitContext, cluster: ClusterFeed) -> Self {
        Self { role, ctx, cluster }
    }

    /// Whether the cluster register allows splits now: one GET.
    fn enabled(&self) -> Result<bool, RestError> {
        self.cluster
            .read()
            .map_err(|e| RestError::exception(503, Exception::new("unavailable", e.to_string())))?;
        let now = self.cluster.live().current();
        Ok(now
            .values
            .get(SPLIT_ENABLED.key())
            .and_then(|v| SPLIT_ENABLED.parse(v).ok())
            .unwrap_or(SPLIT_ENABLED.default()))
    }

    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        if !self.enabled()? {
            return Err(RestError::illegal_argument(format!(
                // ALLOC: error path; one message.
                "unit splits are off: set [{}] to true in the cluster settings",
                SPLIT_ENABLED.key()
            )));
        }
        let name = req.path_param("index").unwrap_or_default();
        let unit = req.path_param("unit").unwrap_or_default();
        let unit: u32 = unit.parse().map_err(|_| {
            // ALLOC: error path; one message.
            RestError::illegal_argument(format!("[{unit}] is not a unit id"))
        })?;
        let index = self
            .role
            .index_info(&name)
            .ok_or_else(|| index_not_found(&name))?;
        let done = self
            .role
            .split_unit(&self.ctx, &index, unit)
            .map_err(|reason| {
                RestError::exception(409, Exception::new("unit_split_exception", reason))
            })?;
        let mut out = resp.start(200, Some(JSON), Length::Chunked, &[])?;
        write!(
            out,
            "{{\"acknowledged\":true,\"retired\":{},\"left\":{{\"unit\":{},\"docs\":{}}},\
             \"right\":{{\"unit\":{},\"docs\":{}}},\"tail_records\":{}}}",
            done.split.retired.id,
            done.split.left.id,
            done.left_docs,
            done.split.right.id,
            done.right_docs,
            done.tail_records
        )?;
        out.flush()?;
        out.finish()
    }
}

/// The split route, by `POST`.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: Arc<SplitService>) -> Result<Router, RouteError> {
    router.route(
        Method::Post,
        "/_serverless/split/{index}/{unit}",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
    )
}

/// Mounts the split route on `router` for `role`, over `store` as
/// `config` names it.
///
/// # Errors
///
/// The store refusing the base, or the route registered twice.
pub(crate) fn mount(
    router: Router,
    config: &crate::assemble::Config,
    store: &Arc<dyn oss_blob::BlobStore>,
    role: &Arc<WriterRole>,
) -> Result<Router, crate::assemble::AssembleError> {
    let ctx = SplitContext::new(
        Arc::clone(store),
        &config.base,
        config.delete_mode,
        &config.node_id,
        config.index_confirm_millis,
    )
    .map_err(crate::assemble::AssembleError::Store)?;
    let cluster = ClusterFeed::new(Arc::clone(store), &config.base, Arc::new(Live::new()))
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    routes(
        router,
        Arc::new(SplitService::new(Arc::clone(role), ctx, cluster)),
    )
    .map_err(crate::assemble::AssembleError::Route)
}
