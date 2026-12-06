//! Stock's composable template simulation routes over the cached metadata sets.

use std::sync::Arc;

use oss_coordinator::template_admin::Kind;
use oss_coordinator::templates::simulation::{Target, prepare};
use oss_meta::{DocSnapshot, MetaError, new_id};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use super::{Set, TemplateService, failed, legacy_store};
use crate::route_util::{refuse, refused};

const SIMULATION_PARAMS: &[&str] = &["cluster_manager_timeout", "master_timeout"];

pub(super) fn routes(
    mut router: Router,
    service: &Arc<TemplateService>,
) -> Result<Router, RouteError> {
    for (path, index) in [
        ("/_index_template/_simulate/{name}", false),
        ("/_index_template/_simulate_index/{name}", true),
    ] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Post,
            path,
            SIMULATION_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                service.simulate(index, req, resp)
            },
        )?;
    }
    router.route(
        Method::Post,
        "/_index_template/_simulate",
        SIMULATION_PARAMS,
        |req: &mut Request<'_>, _: &mut Response<'_>| {
            check_request(req)?;
            Err(refuse(
                400,
                "action_request_validation_exception",
                "Validation Failed: 1: either index name or index template body must be specified for simulation;",
            ))
        },
    )
}

impl TemplateService {
    fn simulate(
        &self,
        index: bool,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let name = req
            .path_param("name")
            .ok_or_else(|| RestError::illegal_argument("a name is required"))?;
        let temporary_index;
        let target = if index {
            oss_meta::validate_index_or_alias(&name)
                .map_err(|e| RestError::illegal_argument(e.to_string()))?;
            if name.starts_with(".ds-") {
                return Err(refuse(
                    501,
                    "unsupported_template_preview",
                    "previewing a data stream backing index is not supported yet",
                ));
            }
            Target::Index(&name)
        } else {
            req.body().reserve(96)?;
            temporary_index = temporary_name("simulate_template_index_")?;
            Target::Template {
                name: &name,
                index: &temporary_index,
            }
        };
        check_request(req)?;
        req.body().reserve(self.buffer_bytes.saturating_mul(2))?;
        // ALLOC: two scratch buffers a request, buffer_bytes each, reserved above.
        let mut marker = vec![0u8; self.buffer_bytes];
        let mut doc = vec![0u8; self.buffer_bytes];
        let indices = snapshot(&self.index, Kind::Index, req, &mut marker, &mut doc)?;
        // Reserve for parsed nodes, normalized setting paths and the output.
        // Two copies of an alias containing {index} cost at most twice the
        // ratio of a maximum-length index name to the placeholder length.
        let bytes = indices.retained_bytes();
        // The stored JSON parser keeps a fixed token buffer and a key buffer.
        req.body()
            .reserve(bytes.saturating_mul(128).saturating_add(96 << 10))?;
        let index_templates = indices
            .docs()
            .filter(|(n, _)| !n.starts_with(legacy_store::PREFIX));
        let legacy_templates = indices.docs().filter_map(|(name, src)| {
            name.strip_prefix(legacy_store::PREFIX)
                .map(|name| (name, src))
        });
        let Some(preview) = prepare(index_templates, legacy_templates, target).map_err(refused)?
        else {
            return resp.send(200, JSON, b"{}");
        };
        let components = if preview.needs_components() {
            Some(snapshot(
                &self.component,
                Kind::Component,
                req,
                &mut marker,
                &mut doc,
            )?)
        } else {
            None
        };
        let answer = preview
            .render(
                |name| components.as_ref().and_then(|set| set.get(name)),
                |bytes| {
                    req.body().reserve(bytes.saturating_mul(128)).map_err(|_| {
                        oss_coordinator::route::resolve::Refusal::new(
                            429,
                            "circuit_breaking_exception",
                            "template preview exceeds the request memory budget",
                        )
                    })
                },
            )
            .map_err(refused)?;
        // ALLOC: the serialized preview, covered by the reservation above.
        resp.send(200, JSON, answer.to_json().as_bytes())
    }
}

fn check_request(req: &mut Request<'_>) -> Result<(), RestError> {
    if req.param("master_timeout").is_some() && req.param("cluster_manager_timeout").is_some() {
        return Err(refuse(
            400,
            "parse_exception",
            "Please only use one of the request parameters [master_timeout, cluster_manager_timeout].",
        ));
    }
    for key in SIMULATION_PARAMS {
        if let Some(value) = req.param(key) {
            oss_coordinator::indices::time_value::parse(&value, key)
                .map_err(RestError::illegal_argument)?;
        }
    }
    while let Some(chunk) = req.body().next_chunk()? {
        if !chunk.is_empty() {
            return Err(refuse(
                501,
                "unsupported_template_preview",
                "previewing an inline template is not supported yet",
            ));
        }
    }
    Ok(())
}

enum SnapshotError {
    Store(MetaError),
    Budget(RestError),
}

impl From<MetaError> for SnapshotError {
    fn from(error: MetaError) -> Self {
        Self::Store(error)
    }
}

fn snapshot(
    set: &Set,
    kind: Kind,
    req: &mut Request<'_>,
    marker: &mut [u8],
    body: &mut [u8],
) -> Result<Arc<DocSnapshot>, RestError> {
    set.docs
        .snapshot_reserving(&set.cache, marker, body, |bytes| {
            req.body().reserve(bytes).map_err(SnapshotError::Budget)
        })
        .map_err(|e| match e {
            SnapshotError::Store(e) => failed(kind, "", &e),
            SnapshotError::Budget(e) => e,
        })
}

fn temporary_name(prefix: &str) -> Result<String, RestError> {
    let id = new_id().map_err(|e| refuse(500, "template_failure", e.to_string()))?;
    // ALLOC: one generated name of fixed size.
    Ok(format!("{prefix}{}", id.to_ascii_lowercase()))
}
