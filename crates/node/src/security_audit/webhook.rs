//! The `webhook` audit sink: one JSON array a window, posted from its own
//! thread through a bounded queue, never from the request path
//! ([ADR 0171](../../../../docs/adr/0171-audit-parity-stored-config-and-bounded-sinks.md)).
//!
//! The address is a cluster setting. It must be `https` (or `http` when the
//! setting allows it), carries no credentials, follows no redirect, and
//! every address the name resolves to at connect time must be public unless
//! the setting allows private ones: the check runs inside the connection's
//! own name lookup, so a name that changes between a check and a connect
//! cannot reach a private address.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::time::Duration;

use ureq::config::Config;
use ureq::http::Uri;
use ureq::unversioned::resolver::{ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

use super::index_sink::{Pending, gather};
use crate::security_runtime::SecurityRuntime;

/// The longest body posted.
pub const MAX_BODY: usize = 1 << 20;
/// The whole exchange's deadline.
pub const TIMEOUT: Duration = Duration::from_secs(10);
/// The longest address a setting may hold.
pub const MAX_URL: usize = 2048;

/// What the webhook did.
#[derive(Debug, Default)]
pub struct Counters {
    /// Events posted and accepted.
    pub posted: AtomicU64,
    /// Events the endpoint refused, the post failed for, or the address was refused for.
    pub failed: AtomicU64,
}

/// Whether `ip` is an address a webhook may reach without the operator's say.
#[must_use]
pub fn public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.octets()[0] == 0
                // Carrier-grade NAT, 100.64.0.0/10.
                || (v4.octets()[0] == 100 && (64..128).contains(&v4.octets()[1])))
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return public(IpAddr::V4(v4));
            }
            !(v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                // Unique local fc00::/7 and link local fe80::/10.
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80)
        }
    }
}

/// Whether `url` may be posted to: `https`, or `http` when `plain`; a host,
/// no credentials, a bounded length.
#[must_use]
pub fn address_ok(url: &str, plain: bool) -> bool {
    if url.len() > MAX_URL {
        return false;
    }
    let Ok(uri) = url.parse::<Uri>() else {
        return false;
    };
    let scheme = match uri.scheme_str() {
        Some("https") => true,
        Some("http") => plain,
        _ => false,
    };
    scheme && uri.host().is_some() && uri.authority().is_some_and(|a| !a.as_str().contains('@'))
}

/// A name lookup that drops every address the policy refuses.
#[derive(Debug)]
pub(crate) struct Guarded {
    /// Private, loopback and link-local addresses are kept too.
    pub(crate) private_ok: bool,
}

impl Resolver for Guarded {
    fn resolve(
        &self,
        uri: &Uri,
        _config: &Config,
        _timeout: NextTimeout,
    ) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let host = uri.host().unwrap_or_default();
        let port = uri
            .port_u16()
            .unwrap_or(if uri.scheme_str() == Some("https") {
                443
            } else {
                80
            });
        let mut out = self.empty();
        for addr in (host.trim_matches(['[', ']']), port).to_socket_addrs()? {
            if (self.private_ok || public(addr.ip())) && out.len() < 16 {
                out.push(SocketAddr::new(addr.ip(), port));
            }
        }
        if out.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        Ok(out)
    }
}

/// Posts `body` to `url`; the policy decides which addresses are reachable.
///
/// # Errors
///
/// Why the post did not go through.
pub fn post(url: &str, body: &[u8], private_ok: bool) -> Result<(), String> {
    let config = Config::builder()
        .max_redirects(0)
        .proxy(None)
        .max_idle_connections(0)
        .http_status_as_error(false)
        .timeout_global(Some(TIMEOUT))
        .build();
    let agent =
        ureq::Agent::with_parts(config, DefaultConnector::default(), Guarded { private_ok });
    let response = agent
        .post(url)
        .header("content-type", "application/json")
        .send(body)
        .map_err(|e| e.to_string())?;
    if response.status().is_success() {
        Ok(())
    } else {
        Err(format!("the endpoint answered {}", response.status()))
    }
}

/// The webhook thread's loop: one post a window, none while idle.
pub fn run(
    rx: &Receiver<Pending>,
    runtime: &Arc<SecurityRuntime>,
    clock: &(dyn Fn() -> u64 + Send + Sync),
    counters: &Counters,
) {
    while let Some(window) = gather(rx, runtime) {
        let held = runtime.current();
        let n = u64::try_from(window.len()).unwrap_or(u64::MAX);
        let url = held.audit_webhook.as_deref().unwrap_or_default();
        let body = window.body(clock());
        let sent = if body.len() > MAX_BODY || !address_ok(url, held.audit_webhook_plain) {
            Err("the address or the body is refused".to_owned())
        } else {
            post(url, &body, held.audit_webhook_private)
        };
        match sent {
            Ok(()) => counters.posted.fetch_add(n, Ordering::Relaxed),
            Err(_) => counters.failed.fetch_add(n, Ordering::Relaxed),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/security-parity AC-44
    #[test]
    fn only_public_addresses_are_public() {
        for ip in [
            "127.0.0.1",
            "10.1.2.3",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "100.64.0.1",
            "224.0.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
            "::ffff:10.0.0.1",
            "::",
        ] {
            assert!(!public(ip.parse().expect("ip")), "{ip}");
        }
        for ip in ["8.8.8.8", "1.1.1.1", "2606:4700::1111", "::ffff:8.8.8.8"] {
            assert!(public(ip.parse().expect("ip")), "{ip}");
        }
    }

    // docs/specs/security-parity AC-44
    #[test]
    fn an_address_is_https_without_credentials_and_bounded() {
        assert!(address_ok("https://hooks.example.com/a?b=c", false));
        assert!(!address_ok("http://hooks.example.com/a", false));
        assert!(address_ok("http://hooks.example.com/a", true));
        assert!(!address_ok("https://user:pw@hooks.example.com/", false));
        assert!(!address_ok("ftp://hooks.example.com/", true));
        assert!(!address_ok("not a url", true));
        assert!(!address_ok(
            &format!("https://h.example/{}", "a".repeat(MAX_URL)),
            false
        ));
    }
}
