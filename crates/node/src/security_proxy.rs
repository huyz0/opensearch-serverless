//! The trusted-proxy domain (stock's `proxy` and `extended-proxy`): a proxy proven by a listed
//! certificate name or the shared proxy secret, never by address, names its client's user,
//! backend roles and attributes in headers
//! ([ADR 0140](../../../docs/adr/0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md)).

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use oss_coordinator::security::Config;
use oss_rest::{Admission, Claim, Identity, ProxyClaims, ProxyHeaders};

use crate::security_auth::{FAILURE_WINDOW_MILLIS, MAX_FAILURES, Refusal};
use crate::security_guard::ANONYMOUS_USER;
use crate::security_setting::ProxySettings;
use crate::security_state::Clock;

/// The longest user name or role a proxy may send, in bytes.
pub const MAX_NAME_BYTES: usize = 256;
/// The most roles one request may carry.
pub const MAX_ROLES: usize = 64;
/// The most attribute headers one request may carry.
pub const MAX_ATTRIBUTES: usize = 32;
/// The longest attribute value, in bytes.
pub const MAX_ATTRIBUTE_BYTES: usize = 1024;
/// User name and backend role prefixes no proxy may claim: certificate identities here (an
/// attribute value or a whole DN), and stock's plugin and token users.
const RESERVED_PREFIXES: [&str; 4] = ["cert:", "certdn:", "plugin:", "token:"];

/// What the proxy domain makes of one request.
#[derive(Debug)]
pub enum Outcome {
    /// Not a proxy's request; its proxy headers, if any, were dropped unread.
    NotProxy,
    /// A proxy's request naming no user: the request's other credentials decide.
    NoUser,
    /// The user the proxy named.
    Admit(Arc<Identity>),
    /// Refused, and the domain chain stops; the note goes to the audit log.
    Refuse(Refusal, &'static str),
}

/// The proxy domain: its settings and the one failure bucket wrong secrets share.
pub struct ProxyDomain {
    settings: ProxySettings,
    failures: Mutex<(u64, u32)>,
    clock: Clock,
}

impl ProxyDomain {
    /// A domain over `settings`, timing secret failures by `clock`.
    #[must_use]
    pub fn new(settings: ProxySettings, clock: Clock) -> Self {
        Self {
            settings,
            failures: Mutex::new((0, 0)),
            clock,
        }
    }

    /// The headers the server takes out of every request for this domain.
    #[must_use]
    pub fn headers(&self) -> ProxyHeaders {
        ProxyHeaders::new(
            &self.settings.user_header,
            &self.settings.roles_header,
            self.settings.attr_prefix.as_deref(),
        )
    }

    /// Whether `subject` is a listed proxy's certificate name; a whole DN (`dn`) matches only
    /// a list of DNs, and an attribute value only a list of values.
    #[must_use]
    pub fn lists(&self, subject: Option<&str>, dn: bool) -> bool {
        dn == self.settings.subjects_dn
            && subject.is_some_and(|s| self.settings.subjects.iter().any(|l| &**l == s))
    }

    /// What `req` is to this domain, checking a claimed user against the configuration
    /// `config` reads, which is read only for a proven proxy that names a user.
    pub fn claim(
        &self,
        req: &Admission<'_>,
        config: &dyn Fn() -> Result<Arc<Config>, Refusal>,
    ) -> Outcome {
        let Some(claims) = req.proxy_claims() else {
            return Outcome::NotProxy;
        };
        if !self.lists(req.subject(), req.subject_is_dn()) {
            match self.secret(req, claims) {
                Ok(true) => {}
                Ok(false) => return Outcome::NotProxy,
                Err(outcome) => return outcome,
            }
        }
        let mut users = claims.values(Claim::User);
        let Some(user) = users.next() else {
            return Outcome::NoUser;
        };
        if users.next().is_some() {
            return Outcome::Refuse(Refusal::Unauthorized, "repeated proxy user header");
        }
        let Some(user) = name(user) else {
            return Outcome::Refuse(Refusal::Unauthorized, "unusable proxy user");
        };
        if RESERVED_PREFIXES.iter().any(|p| user.starts_with(p)) || user == ANONYMOUS_USER {
            return Outcome::Refuse(Refusal::Unauthorized, "reserved proxy user");
        }
        let config = match config() {
            Ok(config) => config,
            Err(refusal) => return Outcome::Refuse(refusal, "configuration unavailable"),
        };
        if config.user(user).is_some() || config.is_admin(user) {
            return Outcome::Refuse(Refusal::Unauthorized, "proxy user names a stored user");
        }
        let Some(roles) = self.roles(claims.values(Claim::Roles)) else {
            return Outcome::Refuse(Refusal::Unauthorized, "unusable proxy roles");
        };
        let Some(attributes) = attributes(claims.attributes(), user) else {
            return Outcome::Refuse(Refusal::Unauthorized, "unusable proxy attributes");
        };
        let forwarded = forwarded_for(claims);
        Outcome::Admit(Identity::proxied(
            Arc::from(user),
            roles,
            attributes,
            forwarded,
        ))
    }

    /// Whether the request proves itself a proxy's by the shared secret: `Ok(false)` when it
    /// sends none, an outcome to answer when it sends one that does not prove it.
    fn secret(&self, req: &Admission<'_>, claims: &ProxyClaims<'_>) -> Result<bool, Outcome> {
        let mut sent = claims.values(Claim::Secret);
        let Some(first) = sent.next() else {
            return Ok(false);
        };
        // Only over a connection the edge vouched for, so a sender that reaches the node
        // another way neither proves anything nor fills the shared bucket.
        if req.remote_address().is_none() {
            return Err(Outcome::Refuse(
                Refusal::Unauthorized,
                "unvouched proxy secret",
            ));
        }
        let proven = sent.next().is_none()
            && self.settings.secret.as_ref().is_some_and(|d| {
                let given = ring::digest::digest(&ring::digest::SHA256, first);
                d.0.iter()
                    .zip(given.as_ref())
                    .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                    == 0
            });
        if proven {
            return Ok(true);
        }
        // A match is always admitted, so a flood of wrong values cannot lock the real proxy
        // out; only the answers to wrong values are throttled.
        let now = (self.clock)();
        if self.throttled(now) {
            return Err(Outcome::Refuse(
                Refusal::Throttled,
                "proxy secret throttled",
            ));
        }
        self.failed(now);
        Err(Outcome::Refuse(Refusal::Unauthorized, "wrong proxy secret"))
    }

    fn throttled(&self, now: u64) -> bool {
        let failures = self
            .failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        now.saturating_sub(failures.0) < FAILURE_WINDOW_MILLIS && failures.1 >= MAX_FAILURES
    }

    fn failed(&self, now: u64) {
        let mut failures = self
            .failures
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // The window opens at the first failure in it.
        if failures.1 == 0 || now.saturating_sub(failures.0) >= FAILURE_WINDOW_MILLIS {
            *failures = (now, 0);
        }
        failures.1 = failures.1.saturating_add(1);
    }

    /// The backend roles the one roles header names, trimmed, empty entries dropped; `None`
    /// for a repeated header or one past the limits.
    fn roles<'b>(&self, mut sent: impl Iterator<Item = &'b [u8]>) -> Option<Vec<String>> {
        let Some(raw) = sent.next() else {
            return Some(Vec::new());
        };
        if sent.next().is_some() {
            return None;
        }
        let raw = std::str::from_utf8(raw).ok()?;
        // ALLOC: at most MAX_ROLES names of at most MAX_NAME_BYTES each.
        let mut roles = Vec::new();
        for role in raw.split(self.settings.separator.as_str()).map(str::trim) {
            if role.is_empty() {
                continue;
            }
            let reserved = RESERVED_PREFIXES.iter().any(|p| role.starts_with(p));
            if roles.len() >= MAX_ROLES
                || role.len() > MAX_NAME_BYTES
                || has_control(role)
                || reserved
            {
                return None;
            }
            roles.push(role.to_owned());
        }
        Some(roles)
    }
}

fn has_control(s: &str) -> bool {
    s.chars().any(char::is_control)
}

/// A user name: UTF-8, not empty, at most [`MAX_NAME_BYTES`], no control character.
fn name(raw: &[u8]) -> Option<&str> {
    let name = std::str::from_utf8(raw).ok()?;
    (!name.is_empty() && name.len() <= MAX_NAME_BYTES && !has_control(name)).then_some(name)
}

/// The attributes as stock names them, `attr.proxy.<name>`, ending with `attr.proxy.username`;
/// `None` for a repeated name or anything past the limits.
fn attributes<'b>(
    sent: impl Iterator<Item = (&'b [u8], &'b [u8])>,
    user: &str,
) -> Option<Vec<(Box<str>, Box<str>)>> {
    // ALLOC: at most MAX_ATTRIBUTES entries of bounded names and values, plus the user name.
    let mut out: Vec<(Box<str>, Box<str>)> = Vec::new();
    for (raw_name, raw_value) in sent {
        if out.len() >= MAX_ATTRIBUTES || raw_value.len() > MAX_ATTRIBUTE_BYTES {
            return None;
        }
        let suffix = std::str::from_utf8(raw_name).ok()?.to_ascii_lowercase();
        let value = std::str::from_utf8(raw_value).ok()?;
        if has_control(value) {
            return None;
        }
        // ALLOC: one attribute name, bounded by the header limit.
        let key: Box<str> = format!("attr.proxy.{suffix}").into();
        if out.iter().any(|(k, _)| *k == key) {
            return None;
        }
        // The user name is set from the user header, as on stock.
        if suffix != "username" {
            out.push((key, value.into()));
        }
    }
    out.push(("attr.proxy.username".into(), user.into()));
    Some(out)
}

/// The address the trusted proxy appended: the rightmost `X-Forwarded-For` entry across every
/// line. `None` with no header; `Some(None)` when that entry does not parse.
fn forwarded_for(claims: &ProxyClaims<'_>) -> Option<Option<SocketAddr>> {
    let last = claims.values(Claim::ForwardedFor).last()?;
    let entry = std::str::from_utf8(last)
        .ok()
        .and_then(|line| line.rsplit(',').next())
        .map(str::trim)
        .unwrap_or_default();
    Some(parse_entry(entry))
}

/// An address entry: `ip`, `ip:port` or `[v6]:port`.
fn parse_entry(entry: &str) -> Option<SocketAddr> {
    if let Ok(ip) = entry.parse::<IpAddr>() {
        return Some(SocketAddr::new(ip, 0));
    }
    entry.parse::<SocketAddr>().ok()
}

/// The domains in front of the stored users: a trusted proxy and anonymous login.
#[derive(Default)]
pub struct Front {
    proxy: Option<ProxyDomain>,
    anonymous: bool,
    jwt_header: Option<Box<str>>,
    jwt_url_parameter: Option<Box<str>>,
}

impl crate::security_auth::Authenticator {
    /// Puts `settings`' proxy and anonymous domains in front of the others, timing proxy
    /// secret failures by `clock`.
    #[must_use]
    pub fn with_front(
        mut self,
        settings: &crate::security_setting::FrontSettings,
        clock: Clock,
    ) -> Self {
        self.front = Front {
            proxy: settings.proxy.clone().map(|p| ProxyDomain::new(p, clock)),
            anonymous: settings.anonymous,
            jwt_header: settings.jwt_header.as_deref().map(Box::from),
            jwt_url_parameter: settings.jwt_url_parameter.as_deref().map(Box::from),
        };
        self
    }

    /// The custom header a token is read from (stock's `jwt_header`), if one is set.
    #[must_use]
    pub fn jwt_header(&self) -> Option<&str> {
        self.front.jwt_header.as_deref()
    }

    /// The query parameter a token is read from (stock's `jwt_url_parameter`), if one is set.
    #[must_use]
    pub fn jwt_url_parameter(&self) -> Option<&str> {
        self.front.jwt_url_parameter.as_deref()
    }

    /// The trusted-proxy domain, if one is configured.
    #[must_use]
    pub fn proxy(&self) -> Option<&ProxyDomain> {
        self.front.proxy.as_ref()
    }

    /// Whether anonymous login is on.
    #[must_use]
    pub fn anonymous(&self) -> bool {
        self.front.anonymous
    }
}

/// `router` taking the proxy headers of `auth`'s proxy domain, and its JWT URL parameter, out
/// of every request.
#[must_use]
pub fn proxy_headers(
    router: oss_rest::Router,
    auth: &crate::security_auth::Authenticator,
) -> oss_rest::Router {
    let router = match auth.proxy() {
        Some(domain) => router.with_proxy_headers(domain.headers()),
        None => router,
    };
    match auth.jwt_url_parameter() {
        Some(name) => router.with_token_param(name),
        None => router,
    }
}

/// Refuses a JWT URL parameter that a route, or every route, also takes: taking it out of the
/// query would hide it from them.
///
/// # Errors
///
/// The refusal, naming the parameter.
pub(crate) fn free_token_param(router: &oss_rest::Router) -> Result<(), String> {
    match router.token_param() {
        Some(name) if router.takes_param(name) => Err(format!(
            "serverless.security.authn.jwt.url_parameter [{name}] is a parameter a route takes"
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
#[path = "security_proxy_tests.rs"]
mod tests;
