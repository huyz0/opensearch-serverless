//! `whoami` and `health`: the two small answers clients and load balancers ask
//! (docs/specs/security-probes/SPEC.md).

use std::sync::Arc;

use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use super::SecurityService;

/// The `health` answer: the node runs in strict mode and is up.
const HEALTH: &str = r#"{"message":null,"mode":"strict","status":"UP"}"#;

/// `GET|POST /_plugins/_security/whoami` and `/health`.
///
/// `whoami` answers whether the caller holds `all_access`; there is no client
/// certificate to name, so `dn` is null, and `is_admin` is role-based rather than
/// certificate-based. Both need a signed-in caller.
///
/// # Errors
///
/// A route registered twice.
pub fn probe_routes(
    mut router: Router,
    service: &Arc<SecurityService>,
) -> Result<Router, RouteError> {
    for method in [Method::Get, Method::Post] {
        let service = Arc::clone(service);
        router = router.route(
            method,
            "/_plugins/_security/whoami",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                // Without security state nobody is an administrator: fail closed.
                let admin = service.state.is_some() && service.admin_only(req)?.is_none();
                let body = format!(
                    "{{\"dn\":null,\"is_admin\":{admin},\"is_node_certificate_request\":false}}"
                );
                resp.send(200, JSON, body.as_bytes())
            },
        )?;
        router = router.route(
            method,
            "/_plugins/_security/health",
            &[],
            move |_: &mut Request<'_>, resp: &mut Response<'_>| {
                resp.send(200, JSON, HEALTH.as_bytes())
            },
        )?;
    }
    Ok(router)
}
