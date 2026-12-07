//! `POST /_plugins/_security/api/authtoken`: Dashboards exchanges the IdP's `SAMLResponse` for
//! a bearer token (docs/adr/0146). Open to a caller with no credentials; the guard lets only
//! this path through without them.

use std::sync::Arc;

use oss_rest::{JSON, Length, Method, Request, Response, RestError, RouteError, Router};

use super::SecurityService;
use crate::route_util::{read_body, refuse};
use crate::security_saml::exchange::MAX_BODY;
use crate::security_saml::service::{Refused, Saml};

/// The exchange path.
pub const AUTHTOKEN: &str = "/_plugins/_security/api/authtoken";
const TEXT: &str = "text/plain; charset=UTF-8";

/// Registers the exchange when the node has a SAML slot; while the slot holds no domain the
/// path answers as one nothing serves.
///
/// # Errors
///
/// A route registered twice.
pub fn saml_routes(router: Router, service: &Arc<SecurityService>) -> Result<Router, RouteError> {
    let Some(slot) = service.saml.clone() else {
        return Ok(router);
    };
    router.route(
        Method::Post,
        AUTHTOKEN,
        &[],
        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
            let Some(saml) = slot.current() else {
                return Err(RestError::no_handler(req.raw_path(), Method::Post));
            };
            let body = read_body(req, MAX_BODY, "a SAML exchange is larger than 256 KiB")?;
            answer(&saml, &body, resp)
        },
    )
}

fn answer(saml: &Saml, body: &[u8], resp: &mut Response<'_>) -> Result<(), RestError> {
    match saml.exchange(body) {
        Ok(token) => resp.send(200, JSON, token.as_bytes()),
        Err(Refused::BadRequest(reason)) => Err(refuse(400, "security_exception", reason)),
        Err(Refused::Throttled) => resp.send(429, TEXT, b"Too many authentication attempts"),
        Err(Refused::Unauthorized(_)) => {
            let challenge = saml.challenge();
            let headers: Vec<(&str, &str)> = challenge
                .as_deref()
                .map(|c| vec![("WWW-Authenticate", c)])
                .unwrap_or_default();
            let body = b"Unauthorized";
            let mut w = resp.start(401, Some(TEXT), Length::Known(body.len() as u64), &headers)?;
            std::io::Write::write_all(&mut w, body)?;
            w.finish()
        }
    }
}
