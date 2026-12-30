//! `/_plugins/_geospatial`: the GeoJSON upload of `geo_point` features and
//! this node's request counts.
//!
//! One upload is one `_bulk` of its parsable features, and the index is
//! created with the mapped field only when no index has that name. A feature
//! that does not parse, or that the writer refuses, is named by its position
//! in `data` in the answer; the rest are written.

mod plan;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Instant;

use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use oss_writer::bulk::{Defaults, ItemResult};
use serde_json::{Value, json};

use crate::bulk_route::BulkService;
use crate::index_route::IndexService;
use crate::route_util::{read_body_or, refuse};
use plan::{Failure, MAX_FEATURES, Refused};

/// The most bytes of one upload's body.
const MAX_BODY: usize = 8 << 20;

/// The query parameters an upload or stats request accepts.
const PARAMS: &[&str] = &["timeout", "master_timeout", "cluster_manager_timeout"];

/// Serves the upload and stats routes.
pub struct GeoUpload {
    bulk: Arc<BulkService>,
    indices: Arc<IndexService>,
    node: String,
    requests: AtomicU64,
    features: AtomicU64,
    failures: AtomicU64,
}

impl GeoUpload {
    /// A service writing through `bulk` and creating through `indices`, for `node`.
    pub fn new(bulk: Arc<BulkService>, indices: Arc<IndexService>, node: &str) -> Self {
        Self {
            bulk,
            indices,
            node: node.to_owned(),
            requests: AtomicU64::new(0),
            features: AtomicU64::new(0),
            failures: AtomicU64::new(0),
        }
    }

    fn upload(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let started = Instant::now();
        let body = read_body_or(req, MAX_BODY, &|| too_big("the body is over 8 MiB"))?;
        let plan = plan::read(&body).map_err(|r| match r {
            Refused::Invalid(reason) => refuse(400, "illegal_argument_exception", reason),
            Refused::TooMany => too_big(format!("an upload takes at most {MAX_FEATURES} features")),
        })?;
        // The body names the index, so the router's placement asks it here.
        req.place_item(&plan.index)
            .map_err(|(status, e)| RestError::exception(status, e))?;
        let created = self
            .indices
            .ensure_geo_point(req, &plan.index, &plan.field)?;
        let mut failures = plan.failures;
        let mut written = 0u64;
        if !plan.positions.is_empty() {
            let defaults = Defaults {
                index: Some(plan.index.clone()),
                routing: None,
                pipeline: None,
                require_alias: false,
                index_map: None,
            };
            let items = self.bulk.apply(&defaults, &plan.body)?;
            for (item, position) in items.iter().zip(&plan.positions) {
                match &item.result {
                    ItemResult::Failed { error, .. } => failures.push(Failure {
                        index: *position,
                        reason: error.reason().to_owned(),
                    }),
                    _ => written = written.saturating_add(1),
                }
            }
            failures.sort_by_key(|f| f.index);
        }
        self.requests.fetch_add(1, Ordering::Relaxed);
        self.features.fetch_add(written, Ordering::Relaxed);
        self.failures
            .fetch_add(failures.len() as u64, Ordering::Relaxed);
        let took = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let answer = json!({
            "index": plan.index,
            "created": created,
            "took": took,
            "uploaded": written,
            "errors": !failures.is_empty(),
            "failures": failures
                .iter()
                .map(|f| json!({"index": f.index, "reason": f.reason}))
                .collect::<Vec<Value>>(),
        });
        resp.send(200, JSON, answer.to_string().as_bytes())
    }

    fn stats(&self, _req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let answer = json!({
            "nodes": {self.node.as_str(): {"upload": {
                "requests": self.requests.load(Ordering::Relaxed),
                "features": self.features.load(Ordering::Relaxed),
                "failures": self.failures.load(Ordering::Relaxed),
            }}}
        });
        resp.send(200, JSON, answer.to_string().as_bytes())
    }
}

fn too_big(reason: impl Into<String>) -> RestError {
    refuse(413, "content_too_long_exception", reason)
}

/// Mounts the upload and stats routes.
///
/// # Errors
///
/// A route the router already holds.
pub fn routes(router: Router, service: Arc<GeoUpload>) -> Result<Router, RouteError> {
    router.mount_for("geospatial", |router| {
        let up = Arc::clone(&service);
        router
            .route(
                Method::Post,
                "/_plugins/_geospatial/geojson/_upload",
                PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| up.upload(req, resp),
            )?
            .route(
                Method::Get,
                "/_plugins/_geospatial/_stats",
                PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| service.stats(req, resp),
            )
    })
}
