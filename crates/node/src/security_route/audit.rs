//! `GET /_plugins/_security/api/audit`: the audit log's effective
//! configuration (docs/specs/security-complete/SPEC.md, slice 9).

use std::sync::Arc;

use oss_coordinator::security::access_denied;
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use super::SecurityService;
use crate::security_audit::Audit;

/// The audit routes, for administrators only. `PUT` and `PATCH` answer the
/// refusal stock gives while its configuration is not open to change.
///
/// # Errors
///
/// A route registered twice.
pub fn audit_routes(
    router: Router,
    service: &Arc<SecurityService>,
    audit: &Arc<Audit>,
) -> Result<Router, RouteError> {
    router.mount_for("security", |router| {
        let (read, log) = (Arc::clone(service), Arc::clone(audit));
        let mut router = router.route(
            Method::Get,
            "/_plugins/_security/api/audit",
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                if let Some(refused) = read.admin_only(req)? {
                    return resp.send(refused.status, JSON, refused.body.as_bytes());
                }
                resp.send(200, JSON, log.describe().as_bytes())
            },
        )?;
        for (method, path) in [
            (Method::Put, "/_plugins/_security/api/audit/config"),
            (Method::Patch, "/_plugins/_security/api/audit"),
        ] {
            let service = Arc::clone(service);
            router = router.route(
                method,
                path,
                &[],
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    let refused = match service.admin_only(req)? {
                        Some(refused) => refused,
                        None => access_denied(),
                    };
                    resp.send(refused.status, JSON, refused.body.as_bytes())
                },
            )?;
        }
        Ok(router)
    })
}
