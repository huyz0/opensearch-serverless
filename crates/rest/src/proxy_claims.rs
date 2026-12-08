//! The headers a trusted proxy sends to say who its client is
//! ([ADR 0140](../../../docs/adr/0140-a-trusted-proxy-proves-itself-over-the-edge-channel-never-by-address.md)).
//!
//! When a proxy domain is configured, every request's user, roles, attribute and proxy-secret
//! headers are taken out of its head before the guard, the router or any handler runs, whether
//! or not the request came from a proxy, so only the guard ever reads them. `X-Forwarded-For`
//! is copied, not removed. The guard decides whether the request is a proxy's; this module only
//! carries the raw values.

use std::ops::Range;

use crate::head::Head;
use crate::router::Router;

/// The header a proxy without a certificate presents its shared secret in.
pub const PROXY_SECRET_HEADER: &str = "x-oss-proxy-secret";

/// The header a proxy appends its client's address to.
const FORWARDED_FOR: &[u8] = b"x-forwarded-for";

/// The names of the headers a trusted proxy sends.
#[derive(Debug, Clone)]
pub struct ProxyHeaders {
    user: Box<str>,
    roles: Box<str>,
    attr_prefix: Option<Box<str>>,
}

impl ProxyHeaders {
    /// The user header, the roles header and, for `extended-proxy`, the prefix of the
    /// attribute headers; compared case-insensitively.
    #[must_use]
    pub fn new(user: &str, roles: &str, attr_prefix: Option<&str>) -> Self {
        Self {
            user: user.to_ascii_lowercase().into(),
            roles: roles.to_ascii_lowercase().into(),
            attr_prefix: attr_prefix
                .filter(|p| !p.is_empty())
                .map(|p| p.to_ascii_lowercase().into()),
        }
    }

    /// The claim a header named `name` carries, and whether it is taken out of the head.
    fn pick(&self, name: &[u8]) -> Option<(Claim, bool)> {
        if name.eq_ignore_ascii_case(self.user.as_bytes()) {
            return Some((Claim::User, true));
        }
        if name.eq_ignore_ascii_case(self.roles.as_bytes()) {
            return Some((Claim::Roles, true));
        }
        if name.eq_ignore_ascii_case(PROXY_SECRET_HEADER.as_bytes()) {
            return Some((Claim::Secret, true));
        }
        if name.eq_ignore_ascii_case(FORWARDED_FOR) {
            return Some((Claim::ForwardedFor, false));
        }
        let prefix = self.attr_prefix.as_deref()?.as_bytes();
        let starts = name.len() > prefix.len()
            && name
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix));
        starts.then_some((Claim::Attr, true))
    }

    fn prefix_len(&self) -> usize {
        self.attr_prefix.as_deref().map_or(0, str::len)
    }
}

impl Router {
    /// Takes the headers `headers` names out of every request and hands them to the guard.
    #[must_use]
    pub fn with_proxy_headers(mut self, headers: ProxyHeaders) -> Self {
        self.proxy = Some(headers);
        self
    }
}

/// What a header taken for the guard says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claim {
    /// The user header.
    User,
    /// The roles header.
    Roles,
    /// A header under the attribute prefix.
    Attr,
    /// The shared proxy secret.
    Secret,
    /// An `X-Forwarded-For` line, which stays in the head.
    ForwardedFor,
}

/// The proxy headers one request carried, in the order they came.
#[derive(Debug)]
pub struct ProxyClaims<'a> {
    buf: &'a [u8],
    entries: Vec<(Claim, Range<usize>, Range<usize>)>,
    prefix_len: usize,
}

impl<'a> ProxyClaims<'a> {
    /// Takes `headers`' claims out of `head`, whose ranges point into `buf`.
    pub(crate) fn take(head: &mut Head, buf: &'a [u8], headers: &ProxyHeaders) -> Self {
        // ALLOC: one entry per header the head holds at most, bounded by its header limit.
        let mut entries = Vec::new();
        head.take_claims(buf, |name| headers.pick(name), &mut entries);
        Self {
            buf,
            entries,
            prefix_len: headers.prefix_len(),
        }
    }

    /// Every value of `claim`, in order.
    pub fn values(&self, claim: Claim) -> impl Iterator<Item = &'a [u8]> + '_ {
        self.entries
            .iter()
            .filter(move |(c, _, _)| *c == claim)
            .map(|(_, _, v)| &self.buf[v.clone()])
    }

    /// Every attribute header as its name after the prefix and its value, in order.
    pub fn attributes(&self) -> impl Iterator<Item = (&'a [u8], &'a [u8])> + '_ {
        self.entries
            .iter()
            .filter(|(c, _, _)| *c == Claim::Attr)
            .map(|(_, n, v)| {
                let name = &self.buf[n.clone()];
                (
                    name.get(self.prefix_len..).unwrap_or_default(),
                    &self.buf[v.clone()],
                )
            })
    }

    /// Whether the request carried a user, roles, attribute or secret header.
    pub fn claims_anything(&self) -> bool {
        self.entries
            .iter()
            .any(|(c, _, _)| *c != Claim::ForwardedFor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head_of(raw: &[u8]) -> Head {
        let mut head = Head::new(64);
        head.parse(raw, raw.len()).expect("parses");
        head
    }

    #[test]
    fn the_proxy_headers_are_taken_and_forwarded_for_is_copied() {
        let raw = b"GET / HTTP/1.1\r\nX-Proxy-User: alice\r\nx-proxy-roles: a,b\r\n\
X-Proxy-Ext-Dept: eng\r\nx-oss-proxy-secret: s\r\nX-Forwarded-For: 1.2.3.4\r\n\
x-proxy-ext-: empty\r\nAccept: */*\r\n\r\n";
        let mut head = head_of(raw);
        let headers = ProxyHeaders::new("X-Proxy-User", "x-proxy-roles", Some("X-Proxy-Ext-"));
        let claims = ProxyClaims::take(&mut head, raw, &headers);
        assert!(claims.claims_anything());
        assert_eq!(claims.values(Claim::User).collect::<Vec<_>>(), [b"alice"]);
        assert_eq!(claims.values(Claim::Roles).collect::<Vec<_>>(), [b"a,b"]);
        assert_eq!(claims.values(Claim::Secret).collect::<Vec<_>>(), [b"s"]);
        assert_eq!(
            claims.values(Claim::ForwardedFor).collect::<Vec<_>>(),
            [b"1.2.3.4"]
        );
        let attrs: Vec<_> = claims.attributes().collect();
        assert_eq!(attrs, [(&b"Dept"[..], &b"eng"[..])]);
        // The bare prefix is not an attribute, and neither it nor the others but
        // X-Forwarded-For are left in the head.
        assert_eq!(head.header(raw, "x-forwarded-for"), Some("1.2.3.4"));
        assert_eq!(head.header(raw, "x-proxy-ext-"), Some("empty"));
        assert_eq!(head.header(raw, "x-proxy-user"), None);
        assert_eq!(head.header(raw, "x-proxy-roles"), None);
        assert_eq!(head.header(raw, "x-proxy-ext-dept"), None);
        assert_eq!(head.header(raw, PROXY_SECRET_HEADER), None);
        assert_eq!(head.header_count(), 3);
    }

    #[test]
    fn without_a_prefix_no_header_is_an_attribute_and_forwarded_for_alone_claims_nothing() {
        let raw = b"GET / HTTP/1.1\r\nx-proxy-ext-dept: eng\r\nx-forwarded-for: 1.2.3.4\r\n\r\n";
        let mut head = head_of(raw);
        let headers = ProxyHeaders::new("x-proxy-user", "x-proxy-roles", Some(""));
        let claims = ProxyClaims::take(&mut head, raw, &headers);
        assert!(!claims.claims_anything());
        assert_eq!(claims.attributes().count(), 0);
        assert_eq!(head.header_count(), 2);
    }
}
