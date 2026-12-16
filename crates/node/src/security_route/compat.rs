//! Stock 3.10 route forms beside the ones the rest of this module serves
//! (docs/specs/security-parity/SPEC.md, slice 2): the deprecated singular
//! `api/user` and `api/actiongroup`, `PUT` of a whole kind, the per-user cache
//! flush, and `POST authinfo`. The `/_opendistro/_security` spelling of every
//! route is the router's legacy prefix, registered by [`super::all`].

use std::sync::Arc;

use oss_coordinator::security::{Answer, Kind};
use oss_doc::mapping::json::write_str;
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use super::SecurityService;
use crate::security_state::SecurityState;

/// The `Warning` an answer under `/_opendistro/_security` carries, stock's text.
pub const LEGACY_WARNING: &str = "299 - \"[_opendistro/_security] is a deprecated endpoint path. Please use _plugins/_security instead.\"";

/// The deprecated singular names, served as their plural kinds are.
const SINGULAR: [(Kind, &str, &str); 2] = [
    (
        Kind::InternalUsers,
        "/_plugins/_security/api/user",
        "/_plugins/_security/api/user/{name}",
    ),
    (
        Kind::ActionGroups,
        "/_plugins/_security/api/actiongroup",
        "/_plugins/_security/api/actiongroup/{name}",
    ),
];

/// The kinds stock 3.10 takes a whole-kind `PUT` for.
const PUT_KINDS: [(Kind, &str); 3] = [
    (Kind::Roles, "/_plugins/_security/api/roles"),
    (Kind::RolesMapping, "/_plugins/_security/api/rolesmapping"),
    (Kind::ActionGroups, "/_plugins/_security/api/actiongroups"),
];

fn send(resp: &mut Response<'_>, answer: &Answer) -> Result<(), oss_rest::RestError> {
    resp.send(answer.status, JSON, answer.body.as_bytes())
}

/// Registers the stock route forms above.
///
/// # Errors
///
/// A route registered twice.
pub fn compat_routes(
    router: Router,
    service: &Arc<SecurityService>,
    state: Option<&Arc<SecurityState>>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for (kind, list, one) in SINGULAR {
        let s = Arc::clone(service);
        router = router.route(
            Method::Get,
            list,
            if matches!(kind, Kind::InternalUsers | Kind::Tenants) {
                super::PAGE_PARAMS
            } else {
                &[]
            },
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                if let Some(refused) = s.admin_only(req)? {
                    return send(resp, &refused);
                }
                if let Some(refused) = s.endpoint_disabled(req, kind)? {
                    return send(resp, &refused);
                }
                let answer = s.read_all(kind, req)?;
                send(resp, &answer)
            },
        )?;
        for method in [Method::Get, Method::Put, Method::Delete] {
            let s = Arc::clone(service);
            router = router.route(
                method,
                one,
                &[],
                move |req: &mut Request<'_>, resp: &mut Response<'_>| s.handle(kind, req, resp),
            )?;
        }
    }
    for (kind, path) in PUT_KINDS {
        let s = Arc::clone(service);
        router = router.route(
            Method::Put,
            path,
            &[],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                if let Some(refused) = s.admin_only(req)? {
                    return send(resp, &refused);
                }
                if let Some(refused) = s.endpoint_disabled(req, kind)? {
                    return send(resp, &refused);
                }
                let answer = s.bulk_put(kind, req)?;
                send(resp, &answer)
            },
        )?;
    }
    let (s, held) = (Arc::clone(service), state.map(Arc::clone));
    router.route(
        Method::Delete,
        "/_plugins/_security/api/cache/user/{username}",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            if let Some(refused) = s.admin_only(req)? {
                return send(resp, &refused);
            }
            let user = req.path_param("username").unwrap_or_default();
            if user.is_empty() {
                return send(resp, &no_username());
            }
            if let Some(state) = &held {
                state.flush_user(&user);
            }
            send(resp, &user_flushed(&user))
        },
    )
}

/// Stock's answer when the name does not decode.
fn no_username() -> Answer {
    Answer {
        status: 500,
        // ALLOC: one answer a request.
        body: r#"{"status":"INTERNAL_SERVER_ERROR","message":"No username provided for cache invalidation."}"#
            .to_owned(),
    }
}

/// Stock's answer to a per-user cache flush.
fn user_flushed(user: &str) -> Answer {
    // ALLOC: one answer a request, bounded by the path.
    let mut text = String::new();
    write_str(&mut text, &format!("Cache invalidated for user: {user}"));
    Answer {
        status: 200,
        // ALLOC: one answer a request.
        body: format!(r#"{{"status":"OK","message":{text}}}"#),
    }
}
