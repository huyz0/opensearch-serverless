//! `securityconfig`, `permissionsinfo`, the routes stock keeps closed, and
//! the cache flush (docs/specs/security-complete/SPEC.md, slice 3).

use std::sync::Arc;

use oss_coordinator::security::{
    Answer, Config, Who, access_denied, cache_flushed, permissionsinfo,
};
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use super::SecurityService;
use crate::route_util::refuse;
use crate::security_state::SecurityState;

/// The configuration and information routes, for administrators only.
///
/// # Errors
///
/// A route registered twice.
pub fn config_routes(
    router: Router,
    service: &Arc<SecurityService>,
    state: &Arc<SecurityState>,
) -> Result<Router, RouteError> {
    let mut router = router;
    // Stock answers 403 to these unless it is set to allow their change.
    for (method, path) in [
        (Method::Get, "/_plugins/_security/api/allowlist"),
        (Method::Put, "/_plugins/_security/api/allowlist"),
        (Method::Get, "/_plugins/_security/api/ssl/certs"),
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
    let read = Arc::clone(service);
    router = router.route(
        Method::Get,
        "/_plugins/_security/api/securityconfig",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            if let Some(refused) = read.admin_only(req)? {
                return resp.send(refused.status, JSON, refused.body.as_bytes());
            }
            let body = read.effective_config()?;
            resp.send(200, JSON, body.as_bytes())
        },
    )?;
    for (method, path) in [
        (Method::Put, "/_plugins/_security/api/securityconfig/config"),
        (Method::Patch, "/_plugins/_security/api/securityconfig"),
    ] {
        let write = Arc::clone(service);
        router = router.route(
            method,
            path,
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                if let Some(refused) = write.admin_only(req)? {
                    return resp.send(refused.status, JSON, refused.body.as_bytes());
                }
                let answer = if req.method() == Method::Patch {
                    write.patch_config(req)?
                } else {
                    write.put_config(req)?
                };
                resp.send(answer.status, JSON, answer.body.as_bytes())
            },
        )?;
    }
    let (info, held) = (Arc::clone(service), Arc::clone(state));
    router = router.route(
        Method::Get,
        "/_plugins/_security/api/permissionsinfo",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            if let Some(refused) = info.admin_only(req)? {
                return resp.send(refused.status, JSON, refused.body.as_bytes());
            }
            let config = held.config().map_err(|_| {
                refuse(
                    503,
                    "security_exception",
                    "the security configuration is unavailable",
                )
            })?;
            let body = permissionsinfo(&config, super::who_of(req));
            resp.send(200, JSON, body.as_bytes())
        },
    )?;
    let (flush, held) = (Arc::clone(service), Arc::clone(state));
    router.route(
        Method::Delete,
        "/_plugins/_security/api/cache",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            if let Some(refused) = flush.admin_only(req)? {
                return resp.send(refused.status, JSON, refused.body.as_bytes());
            }
            held.flush();
            let done = cache_flushed();
            resp.send(done.status, JSON, done.body.as_bytes())
        },
    )
}

/// The plugin's refusal of `name` for a management route, unless `name`
/// holds `all_access`.
pub fn admin_refusal(config: &Config, who: Who<'_>) -> Option<Answer> {
    let name = who.name;
    let roles = config.roles_of(who);
    if config.is_admin(who) || config.grants_admin(&roles) {
        return None;
    }
    // ALLOC: one message on a refused request.
    let mut text = String::new();
    oss_doc::mapping::json::write_str(
        &mut text,
        &format!(
            "No permission to access REST API: User {name} with Security roles [{}] does not have any role privileged for admin access. No client TLS certificate found in request",
            roles.join(", ")
        ),
    );
    Some(Answer {
        status: 403,
        body: format!(r#"{{"status":"FORBIDDEN","message":{text}}}"#),
    })
}
