//! `GET /_plugins/_security/dashboardsinfo` and the tenancy config routes:
//! what Dashboards asks at login to learn who the caller is and whether
//! multi-tenancy is on (docs/specs/security-dashboards/SPEC.md).
//!
//! Multi-tenancy is off on this node, the answer `securityconfig` already
//! gives, so these routes tell Dashboards so and refuse a change.

use std::sync::Arc;

use oss_coordinator::security::Who;
use oss_doc::mapping::json::write_str;
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use super::SecurityService;
use crate::route_util::refuse;

/// The tenancy settings as the node has them: tenancy off, no default tenant.
const TENANCY: &str =
    r#""multitenancy_enabled":false,"private_tenant_enabled":false,"default_tenant":"""#;

/// The sign-in options Dashboards offers: the one domain this node has.
const SIGN_IN: &str = r#""sign_in_options":["BASIC"]"#;

/// The `dashboardsinfo` answer for `name`.
fn info(name: &str) -> String {
    // ALLOC: one answer a request.
    let mut user = String::new();
    write_str(&mut user, name);
    format!(
        "{{\"user_name\":{user},\"not_fail_on_forbidden_enabled\":false,\
         \"opensearch_dashboards_mt_enabled\":false,\
         \"opensearch_dashboards_index\":\".kibana\",\
         \"opensearch_dashboards_server_user\":\"kibanaserver\",{TENANCY},{SIGN_IN}}}"
    )
}

/// The routes: `dashboardsinfo` for any signed-in caller, and the tenancy
/// config read for administrators.
///
/// # Errors
///
/// A route registered twice.
pub fn dashboards_routes(
    router: Router,
    service: &Arc<SecurityService>,
) -> Result<Router, RouteError> {
    let router = router.route(
        Method::Get,
        "/_plugins/_security/dashboardsinfo",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            let who: Who<'_> = super::who_of(req);
            resp.send(200, JSON, info(who.name).as_bytes())
        },
    )?;
    let read = Arc::clone(service);
    let router = router.route(
        Method::Get,
        "/_plugins/_security/api/tenancy/config",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            if let Some(refused) = read.admin_only(req)? {
                return resp.send(refused.status, JSON, refused.body.as_bytes());
            }
            let body = format!("{{{TENANCY},{SIGN_IN}}}");
            resp.send(200, JSON, body.as_bytes())
        },
    )?;
    let write = Arc::clone(service);
    router.route(
        Method::Put,
        "/_plugins/_security/api/tenancy/config",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            if let Some(refused) = write.admin_only(req)? {
                return resp.send(refused.status, JSON, refused.body.as_bytes());
            }
            Err(refuse(
                501,
                "not_implemented",
                "multi-tenancy is off on this node and is not configurable",
            ))
        },
    )
}
