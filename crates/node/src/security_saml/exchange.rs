//! The parts of `POST _plugins/_security/api/authtoken` that need no keys: the body Dashboards
//! sends, the ACS URL it names, and the per-node set of assertions already exchanged.

use std::collections::{HashMap, VecDeque};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use oss_doc::mapping::json::{Json, parse};
use ureq::http::Uri;

#[cfg(test)]
use super::response::MAX_RESPONSE;

/// The most body bytes the route reads.
pub const MAX_BODY: usize = 256 * 1024;
/// The most assertion ids a node remembers.
pub const MAX_REPLAY: usize = 4096;
/// Where Dashboards' ACS lives under its base URL.
pub const ACS_PATH: &str = "/_opendistro/_security/saml/acs";

/// Why a posted body is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Bad {
    /// Not a JSON object: stock answers 400 "JSON could not be parsed".
    Json,
    /// No `SAMLResponse`: stock answers 400.
    Missing,
    /// Anything else: refused as a failed login.
    Invalid(String),
}

/// The name the guard gives a caller of the exchange that sent no credentials; the `saml:`
/// prefix keeps it apart from every stored, directory and token name.
pub const EXCHANGE_CALLER: &str = "saml:exchange";

/// Whether a request is the exchange: `POST` to `api/authtoken` under either prefix.
#[must_use]
pub fn is_exchange(method: Option<oss_rest::Method>, path: &str) -> bool {
    method == Some(oss_rest::Method::Post)
        && matches!(
            path,
            "/_plugins/_security/api/authtoken" | "/_opendistro/_security/api/authtoken"
        )
}

/// What Dashboards posts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Posted {
    /// The decoded `SAMLResponse`.
    pub response: Vec<u8>,
    /// `RequestId`, absent or null for an IdP-initiated login.
    pub request_id: Option<String>,
    /// `acsEndpoint`, when given.
    pub acs_endpoint: Option<String>,
}

/// Reads the posted body.
///
/// # Errors
///
/// [`Bad`]: the body is too large, not a JSON object, has no string `SAMLResponse`, or the response is
/// not base64. The body bound keeps the decoded response under the parser's [`MAX_RESPONSE`](super::response::MAX_RESPONSE).
pub fn posted(body: &[u8]) -> Result<Posted, Bad> {
    if body.len() > MAX_BODY {
        return Err(Bad::Invalid("the body is too large".to_owned()));
    }
    let Ok(Json::Obj(members)) = parse(body) else {
        return Err(Bad::Json);
    };
    let text = |name: &str| -> Result<Option<String>, Bad> {
        match members.iter().find(|(k, _)| k == name).map(|(_, v)| v) {
            None | Some(Json::Null) => Ok(None),
            Some(Json::Str(s)) => Ok(Some(s.clone())),
            Some(_) => Err(Bad::Invalid(format!("[{name}] is not a string"))),
        }
    };
    let encoded = text("SAMLResponse")?.ok_or(Bad::Missing)?;
    // ALLOC: the response without whitespace, at most MAX_BODY.
    let compact: String = encoded
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let response = STANDARD
        .decode(compact)
        .map_err(|_| Bad::Invalid("the SAMLResponse is not base64".to_owned()))?;
    Ok(Posted {
        response,
        request_id: text("RequestId")?.filter(|s| !s.is_empty()),
        acs_endpoint: text("acsEndpoint")?.filter(|s| !s.is_empty()),
    })
}

/// The scheme, host and port of `url`, lower-cased with the default port written out.
fn origin(url: &Uri) -> Option<(String, String, u16)> {
    let scheme = url.scheme_str()?.to_ascii_lowercase();
    let host = url.host()?.to_ascii_lowercase();
    let port = url
        .port_u16()
        .unwrap_or(if scheme == "https" { 443 } else { 80 });
    Some((scheme, host, port))
}

/// The ACS URL a response must name: `endpoint` resolved against `dashboards` as stock's
/// `getAbsoluteAcsEndpoint` does, else Dashboards' own ACS. Stricter than stock: the result must
/// share Dashboards' origin and end in `/saml/acs` or `/saml/acs/idpinitiated`.
///
/// # Errors
///
/// The endpoint is elsewhere, or not a URL.
pub fn acs_url(dashboards: &str, endpoint: Option<&str>) -> Result<String, String> {
    let base = dashboards.trim_end_matches('/');
    let Some(endpoint) = endpoint else {
        return Ok(format!("{base}{ACS_PATH}"));
    };
    let resolved = if endpoint.contains("://") {
        endpoint.to_owned()
    } else if let Some(path) = endpoint.strip_prefix('/') {
        let parsed: Uri = base
            .parse()
            .map_err(|_| "the Dashboards URL is not a URL".to_owned())?;
        let authority = parsed.authority().map(|a| a.as_str()).unwrap_or_default();
        format!(
            "{}://{authority}/{path}",
            parsed.scheme_str().unwrap_or("https")
        )
    } else {
        format!("{base}/{endpoint}")
    };
    let wanted: Uri = base
        .parse()
        .map_err(|_| "the Dashboards URL is not a URL".to_owned())?;
    let given: Uri = resolved
        .parse()
        .map_err(|_| format!("the acsEndpoint [{endpoint}] is not a URL"))?;
    if origin(&given).is_none() || origin(&given) != origin(&wanted) {
        return Err(format!(
            "the acsEndpoint [{endpoint}] is not on the Dashboards URL"
        ));
    }
    let path = given.path();
    if !(path.ends_with("/saml/acs") || path.ends_with("/saml/acs/idpinitiated"))
        || given.query().is_some()
    {
        return Err(format!(
            "the acsEndpoint [{endpoint}] is not a SAML ACS path"
        ));
    }
    Ok(resolved)
}

/// The ids of assertions this node accepted, each kept until it is no longer usable, at most
/// [`MAX_REPLAY`], the oldest dropped first.
#[derive(Debug, Default)]
pub struct Replay {
    until: HashMap<String, i64>,
    order: VecDeque<String>,
}

impl Replay {
    /// Records `id` usable until `until`; false when it is already held and still usable.
    pub fn first_use(&mut self, id: &str, until: i64, now: i64) -> bool {
        if self.until.get(id).is_some_and(|u| *u > now) {
            return false;
        }
        while self.order.len() >= MAX_REPLAY {
            if let Some(old) = self.order.pop_front() {
                self.until.remove(&old);
            }
        }
        if self.until.insert(id.to_owned(), until).is_none() {
            self.order.push_back(id.to_owned());
        }
        true
    }

    /// How many ids are held.
    #[must_use]
    pub fn len(&self) -> usize {
        self.order.len()
    }

    /// Whether none are held.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

#[cfg(test)]
#[path = "exchange_tests.rs"]
mod tests;
