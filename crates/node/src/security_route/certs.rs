//! `GET api/certificates[/{nodeId}]` and `GET api/ssl/certs`
//! ([ADR 0145](../../../../docs/adr/0145-certificate-info-reload-and-upgrade-check.md)).
//!
//! Stock serves them to its super administrator, or, with
//! `plugins.security.restapi.admin.enabled`, to a user whose roles grant
//! `restapi:admin/ssl/certs/info`. Here the switch is the persisted cluster setting; anyone else
//! gets the management API's refusal, an administrator stock's `403` `Access denied`.

use std::sync::Arc;
use std::time::Duration;

use oss_coordinator::security::{Answer, access_denied};
use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};
use oss_transport::actions::security_certs::CertType;

use super::SecurityService;
use crate::security_certs::Certificates;
use crate::security_state::SecurityState;
use crate::time_value::time_millis;

/// The action a role grants to read the certificates.
pub const CERTS_INFO_ACTION: &str = "restapi:admin/ssl/certs/info";

/// How long a listing waits for the nodes when `timeout` is not given, and the most it may ask.
const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_TIMEOUT: Duration = Duration::from_secs(30);

/// Stock's deprecation of the `_plugins` spelling of `ssl/certs`.
const SSL_CERTS_WARNING: &str =
    "299 - \"[/ssl/certs] is a deprecated endpoint. Please use [/certificates] instead.\"";

/// `None` when the caller may use `action`, else stock's refusal: a caller who may not use the
/// management API at all gets that refusal, an administrator stock's `Access denied`.
pub(super) fn ssl_access(
    service: &SecurityService,
    state: &SecurityState,
    req: &Request<'_>,
    action: &str,
) -> Result<Option<Answer>, RestError> {
    if service.settings_held().admin_api {
        let config = state.config().map_err(|_| {
            crate::route_util::refuse(
                503,
                "security_exception",
                "the security configuration is unavailable",
            )
        })?;
        if config.cluster_allows(super::who_of(req), action) {
            return Ok(None);
        }
    }
    Ok(Some(service.admin_only(req)?.unwrap_or_else(access_denied)))
}

/// Stock's `500` `{"status":"INTERNAL_SERVER_ERROR","message":...}`.
fn internal(message: &str) -> Answer {
    // ALLOC: one refusal with a short message.
    let mut body = String::from(r#"{"status":"INTERNAL_SERVER_ERROR","message":"#);
    oss_doc::mapping::json::write_str(&mut body, message);
    body.push('}');
    Answer { status: 500, body }
}

/// The type and deadline a listing asks for, or stock's refusal of an unknown type.
fn listing_params(req: &Request<'_>) -> Result<Result<(CertType, Duration), Answer>, RestError> {
    let cert_type = match req.param("cert_type").as_deref() {
        None | Some("") => CertType::All,
        Some(name) => match CertType::parse(name) {
            Some(t) => t,
            None => {
                return Ok(Err(internal(&format!(
                    "Cannot load SSL certificates info Validation Failed: 1: wrong certificate \
                     type {name}. Please use one of [http, transport, transport_client];."
                ))));
            }
        },
    };
    let timeout = match req.param("timeout") {
        None => DEFAULT_TIMEOUT,
        Some(text) => Duration::from_millis(time_millis("timeout", &text)?).min(MAX_TIMEOUT),
    };
    Ok(Ok((cert_type, timeout)))
}

/// Registers the certificate routes over `certs`.
///
/// # Errors
///
/// A route registered twice.
pub fn certs_routes(
    router: Router,
    service: &Arc<SecurityService>,
    state: &Arc<SecurityState>,
    certs: &Arc<Certificates>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for path in [
        "/_plugins/_security/api/certificates",
        "/_plugins/_security/api/certificates/{nodeId}",
    ] {
        let (service, state, certs) = (Arc::clone(service), Arc::clone(state), Arc::clone(certs));
        router = router.route(
            Method::Get,
            path,
            &["cert_type", "timeout"],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                if let Some(refused) = ssl_access(&service, &state, req, CERTS_INFO_ACTION)? {
                    return resp.send(refused.status, JSON, refused.body.as_bytes());
                }
                let (cert_type, timeout) = match listing_params(req)? {
                    Ok(asked) => asked,
                    Err(refused) => {
                        return resp.send(refused.status, JSON, refused.body.as_bytes());
                    }
                };
                let nodes = req.path_param("nodeId");
                let body = certs
                    .gather(nodes.as_deref(), cert_type, timeout)
                    .map_err(|e| RestError::circuit_breaking(&e, "<certificates>"))?;
                resp.send(200, JSON, body.as_bytes())
            },
        )?;
    }
    let (service, state, certs) = (Arc::clone(service), Arc::clone(state), Arc::clone(certs));
    router.route(
        Method::Get,
        "/_plugins/_security/api/ssl/certs",
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            let answer = match ssl_access(&service, &state, req, CERTS_INFO_ACTION)? {
                Some(refused) => refused,
                None => Answer {
                    status: 200,
                    body: certs.ssl_certs(),
                },
            };
            // The legacy spelling carries the router's own deprecation instead.
            let warning: &[(&str, &str)] = if req.raw_path().starts_with("/_plugins/") {
                &[("Warning", SSL_CERTS_WARNING)]
            } else {
                &[]
            };
            let len = u64::try_from(answer.body.len()).unwrap_or(u64::MAX);
            let mut w = resp.start(answer.status, Some(JSON), Length::Known(len), warning)?;
            std::io::Write::write_all(&mut w, answer.body.as_bytes())?;
            w.finish()
        },
    )
}
