//! `GET` and `POST /_plugins/_security/authinfo`.

use std::sync::Arc;

use oss_coordinator::security::{Who, authinfo_from};
use oss_rest::{JSON, Method, Request, Response, RouteError, Router};

use crate::route_util::refuse;
use crate::security_saml::service::Saml;
use crate::security_saml::slot::SamlSlot;
use crate::security_state::SecurityState;

/// `GET` and `POST /_plugins/_security/authinfo`: who the caller is, its
/// roles and tenants, as the plugin answers.
///
/// # Errors
///
/// A route registered twice.
pub fn authinfo_route(
    router: Router,
    state: &Arc<SecurityState>,
    saml: Option<&Arc<SamlSlot>>,
) -> Result<Router, RouteError> {
    let get = authinfo_one(router, state, saml, Method::Get)?;
    authinfo_one(get, state, saml, Method::Post)
}

fn authinfo_one(
    router: Router,
    state: &Arc<SecurityState>,
    saml: Option<&Arc<SamlSlot>>,
    m: Method,
) -> Result<Router, RouteError> {
    let state = Arc::clone(state);
    let saml = saml.cloned();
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
            let mut body = authinfo_from(
                &config,
                who_of(req),
                req.header("securitytenant"),
                req.remote_address(),
                &carried,
            );
            if let Some(url) = saml
                .as_ref()
                .and_then(|s| s.current())
                .and_then(|s| logout_url(&s, req))
            {
                with_logout(&mut body, &url);
            }
            resp.send(200, JSON, body.as_bytes())
        },
    )
}

/// Who `req` acts as; no one when no guard ran.
pub(crate) fn who_of<'r>(req: &'r Request<'_>) -> Who<'r> {
    req.identity()
        .map_or(Who::stored(""), crate::security_who::who)
}

/// The IdP logout URL of a user an exchanged token vouched for.
fn logout_url(saml: &Saml, req: &Request<'_>) -> Option<String> {
    let identity = req.identity()?;
    saml.logout_url(&|name| identity.attribute(name).map(str::to_owned))
}

/// Puts `url` in place of the answer's closing `"sso_logout_url":null`.
fn with_logout(body: &mut String, url: &str) {
    const NULL: &str = "\"sso_logout_url\":null}";
    if let Some(kept) = body
        .len()
        .checked_sub(NULL.len())
        .filter(|_| body.ends_with(NULL))
    {
        body.truncate(kept);
        body.push_str("\"sso_logout_url\":");
        oss_doc::mapping::json::write_str(body, url);
        body.push('}');
    }
}
