//! `GET` and `POST /_plugins/_security/authinfo`.

use std::sync::Arc;

use oss_coordinator::security::{Who, authinfo_from};
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use crate::route_util::refuse;
use crate::security_state::SecurityState;

/// `GET` and `POST /_plugins/_security/authinfo`: who the caller is, its
/// roles and tenants, as the plugin answers.
///
/// # Errors
///
/// A route registered twice.
pub fn authinfo_route(router: Router, state: &Arc<SecurityState>) -> Result<Router, RouteError> {
    let get = authinfo_one(router, state, Method::Get)?;
    authinfo_one(get, state, Method::Post)
}

fn authinfo_one(
    router: Router,
    state: &Arc<SecurityState>,
    m: Method,
) -> Result<Router, RouteError> {
    let state = Arc::clone(state);
    router.route(
        m,
        "/_plugins/_security/authinfo",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            let config = state.config().map_err(|_| {
                refuse(
                    503,
                    "security_exception",
                    "the security configuration is unavailable",
                )
            })?;
            // ALLOC: one name list a request, bounded by the identity's attribute limit.
            let carried: Vec<&str> = req
                .identity()
                .map(|i| i.attribute_names().collect())
                .unwrap_or_default();
            let body = authinfo_from(
                &config,
                who_of(req),
                req.header("securitytenant"),
                req.remote_address(),
                &carried,
            );
            resp.send(200, JSON, body.as_bytes())
        },
    )
}

/// Who `req` acts as; no one when no guard ran.
pub(crate) fn who_of<'r>(req: &'r Request<'_>) -> Who<'r> {
    req.identity()
        .map_or(Who::stored(""), crate::security_who::who)
}
