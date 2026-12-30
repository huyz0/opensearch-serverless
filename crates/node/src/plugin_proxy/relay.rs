//! The HTTP relay of a request to a Java node and of its answer back: the
//! plugin proxy and the stock member's forwarding share it. It streams both
//! ways through one small buffer and drops the headers a hop must not pass
//! on, or that would let a client speak for this node.

use std::io;
use std::time::Instant;

use oss_rest::Request;
use ureq::http;

#[path = "relay_agent.rs"]
mod agent;
#[path = "relay_answer.rs"]
mod answer;
#[path = "relay_body.rs"]
mod body;
pub(crate) use agent::agent;
#[allow(
    unused_imports,
    reason = "its one caller, the stock member's REST forward, is built only with that mode"
)]
pub(crate) use agent::agent_over;
#[cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
pub(crate) use agent::agent_with;
pub(crate) use answer::relay;
#[allow(
    unused_imports,
    reason = "their one caller, the stock member's REST forward, is built only with that mode"
)]
pub(crate) use answer::{Peeked, ask_marked, peek, read_capped, relay_peeked};
use body::BodyReader;
pub(crate) use body::Gate;

/// The header a route node marks a request with when it sends it to the
/// serverless cluster that owns its names.
pub(crate) const HOP_HEADER: &str = "x-serverless-hop";

/// The bytes copied from an upstream's answer at a time.
pub(crate) const CHUNK: usize = 16 << 10;
/// Headers never forwarded, in either direction.
const HOP_BY_HOP: [&str; 8] = [
    "connection",
    "keep-alive",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
    "content-length",
];

/// Headers naming the client's address that a Java node may trust from a
/// listed internal proxy (`xff.remoteIpHeader`), plus this node's own
/// `X-Forwarded-Host` and `X-Forwarded-Proto`, which are set after the
/// client's are dropped.
const ADDRESS_HEADERS: [&str; 9] = [
    "x-forwarded-for",
    "x-forwarded-host",
    "x-forwarded-proto",
    "x-real-ip",
    "forwarded",
    "true-client-ip",
    "x-client-ip",
    "x-cluster-client-ip",
    "cf-connecting-ip",
];

/// Whether a client header could tell a Java node something this node cannot
/// vouch for: a client address, or a proxy identity under the documented
/// `x-proxy-` names. Stock trusts a proxy identity only once the address
/// header from a listed internal proxy is present, so dropping the address
/// headers is what disables it; the `x-proxy-` rule is defence in depth for
/// the default names.
fn forgeable(lower: &str) -> bool {
    lower.starts_with("x-proxy-")
        || lower.starts_with("x-original-forwarded")
        // What a TLS front says of a client's certificate (oss-rest's
        // trusted headers, and the `X-Client-Cert` some proxies set): no
        // hop forwards it, so a client cannot name a certificate it lacks.
        || lower.starts_with("x-oss-client-")
        || lower == "x-client-cert"
        // A hop between serverless clusters is marked by the node that
        // sends it, never by a client.
        || lower == HOP_HEADER
        || ADDRESS_HEADERS.contains(&lower)
}

/// Sends `req` to `base` (an `http(s)://host[:port]` origin) with its
/// hop-by-hop and address headers dropped and this node's own
/// `X-Forwarded-Host` and `X-Forwarded-Proto` set, streaming at most
/// `max_request_bytes` of its body.
///
/// # Errors
///
/// [`Failed`]: whether anything was sent, a timeout, a body over the limit.
pub(crate) fn send(
    agent: &ureq::Agent,
    base: &str,
    req: &mut Request<'_>,
    declared: Option<u64>,
    max_request_bytes: u64,
) -> Result<http::Response<ureq::Body>, Failed> {
    send_after(agent, base, req, (Vec::new(), declared), max_request_bytes)
}

/// As [`send`], for a body whose first bytes, `read`, the caller has read:
/// they go first, then the rest as it streams; `declared` is the whole
/// body's length, when known.
///
/// # Errors
///
/// As [`send`].
pub(crate) fn send_after(
    agent: &ureq::Agent,
    base: &str,
    req: &mut Request<'_>,
    read: (Vec<u8>, Option<u64>),
    max_request_bytes: u64,
) -> Result<Answer, Failed> {
    send_through(
        agent,
        base,
        req,
        read,
        max_request_bytes,
        (None, None, None),
    )
}

/// As [`send`], no byte of the body, nor its end, handed to the transport
/// after `by`: past it the upstream connection is dropped before the body
/// ends. The connect and each transport write are also capped at the time
/// left at the start, a best effort only: a write the kernel took may
/// still reach the upstream later, and a slow reader stretches a write
/// made of several sends. Fails with [`Failed::Timeout`].
///
/// # Errors
///
/// As [`send`].
#[allow(
    dead_code,
    reason = "its one caller, a route node's divert, is built only on a full node"
)]
pub(crate) fn send_by(
    agent: &ureq::Agent,
    base: &str,
    req: &mut Request<'_>,
    declared: Option<u64>,
    max_request_bytes: u64,
    by: Instant,
) -> Result<Answer, Failed> {
    send_through(
        agent,
        base,
        req,
        (Vec::new(), declared),
        max_request_bytes,
        (None, Some(by), None),
    )
}

/// As [`send_by`], marked with [`HOP_HEADER`] `marker`: a hop to the
/// serverless cluster that owns the request's names.
///
/// # Errors
///
/// As [`send`].
#[allow(
    dead_code,
    reason = "its one caller, a route node's slot divert, is built only on a full node"
)]
pub(crate) fn send_marked_by(
    agent: &ureq::Agent,
    base: &str,
    req: &mut Request<'_>,
    (declared, max_request_bytes): (Option<u64>, u64),
    by: Instant,
    marker: &str,
) -> Result<Answer, Failed> {
    send_through(
        agent,
        base,
        req,
        (Vec::new(), declared),
        max_request_bytes,
        (None, Some(by), Some(marker)),
    )
}

/// As [`send_marked_by`], for a request whose whole body the caller has
/// read as `read`: it is sent as it was read.
///
/// # Errors
///
/// As [`send`].
#[allow(
    dead_code,
    reason = "its one caller, a route node's slot divert, is built only on a full node"
)]
pub(crate) fn send_read_marked_by(
    agent: &ureq::Agent,
    base: &str,
    req: &mut Request<'_>,
    (read, max_request_bytes): (Vec<u8>, u64),
    by: Instant,
    marker: &str,
) -> Result<Answer, Failed> {
    let declared = Some(u64::try_from(read.len()).unwrap_or(u64::MAX));
    send_through(
        agent,
        base,
        req,
        (read, declared),
        max_request_bytes,
        (None, Some(by), Some(marker)),
    )
}

/// As [`send`], the body passed through `gate` as it streams: only what
/// the gate gives out is sent. When the gate refuses, the upstream
/// connection is dropped before the body ends (no pooled connection, no
/// chunked terminator), so the upstream never holds the whole body; the
/// error is then unspecified, and the caller reads the refusal from its
/// gate. The body is bounded by `by` as in [`send_by`].
///
/// # Errors
///
/// As [`send`].
#[allow(
    dead_code,
    reason = "its one caller, a route node's divert, is built only on a full node"
)]
pub(crate) fn send_gated(
    agent: &ureq::Agent,
    base: &str,
    req: &mut Request<'_>,
    declared: Option<u64>,
    max_request_bytes: u64,
    gate: &mut dyn Gate,
    by: Instant,
) -> Result<Answer, Failed> {
    send_through(
        agent,
        base,
        req,
        (Vec::new(), declared),
        max_request_bytes,
        (Some(gate), Some(by), None),
    )
}

fn send_through(
    agent: &ureq::Agent,
    base: &str,
    req: &mut Request<'_>,
    (read, declared): (Vec<u8>, Option<u64>),
    max_request_bytes: u64,
    (gate, by, marker): (Option<&mut dyn Gate>, Option<Instant>, Option<&str>),
) -> Result<Answer, Failed> {
    let left = match by {
        Some(by) => match by.checked_duration_since(Instant::now()) {
            Some(left) if !left.is_zero() => Some(left),
            _ => return Err(Failed::Timeout),
        },
        None => None,
    };
    let mut builder = head(base, req, None)?;
    if let Some(marker) = marker {
        builder = builder.header(HOP_HEADER, marker);
    }
    if let Some(n) = declared {
        builder = builder.header("content-length", n);
    }
    let held = u64::try_from(read.len()).unwrap_or(u64::MAX);
    if held > max_request_bytes {
        return Err(Failed::TooLarge);
    }
    let mut reader = BodyReader::new(
        req.body(),
        max_request_bytes.saturating_sub(held),
        read,
        gate,
        by,
    );
    let mut request = builder
        .body(ureq::SendBody::from_reader(&mut reader))
        .map_err(|e| Failed::Other(e.to_string()))?;
    if let Some(left) = left {
        request = agent
            .configure_request(request)
            .timeout_per_write(Some(left))
            .timeout_connect(Some(
                agent
                    .config()
                    .timeouts()
                    .connect
                    .map_or(left, |c| c.min(left)),
            ))
            .build();
    }
    match agent.run(request) {
        Ok(answer) => Ok(answer),
        Err(_) if reader.over() => Err(Failed::TooLarge),
        Err(_) if reader.late() => Err(Failed::Timeout),
        Err(e) => Err(classify(&e)),
    }
}

/// As [`send`], with `body` in place of the request's own, which the
/// caller has read.
///
/// # Errors
///
/// [`Failed`]: whether anything was sent, a timeout.
#[allow(
    dead_code,
    reason = "its one caller, the stock member's REST forward, is built only with that mode"
)]
pub(crate) fn send_bytes(
    agent: &ureq::Agent,
    base: &str,
    req: &Request<'_>,
    body: &[u8],
) -> Result<http::Response<ureq::Body>, Failed> {
    let request = head(base, req, None)?
        .header("content-length", body.len())
        .body(body)
        .map_err(|e| Failed::Other(e.to_string()))?;
    agent.run(request).map_err(|e| classify(&e))
}

/// As [`send_bytes`], for a request whose answer the caller reads rather
/// than relays: `query` in place of the client's, and the answer asked as
/// plain JSON (the client's `Accept` and `Accept-Encoding` dropped), so
/// nothing the client sent shapes it.
///
/// # Errors
///
/// As [`send_bytes`].
#[allow(
    dead_code,
    reason = "its one caller, the stock member's REST forward, is built only with that mode"
)]
pub(crate) fn send_for_reading(
    agent: &ureq::Agent,
    base: &str,
    req: &Request<'_>,
    query: &str,
    body: &[u8],
) -> Result<http::Response<ureq::Body>, Failed> {
    let request = head(base, req, Some(query))?
        .header("accept", "application/json")
        .header("content-length", body.len())
        .body(body)
        .map_err(|e| Failed::Other(e.to_string()))?;
    agent.run(request).map_err(|e| classify(&e))
}

/// The request line and headers `req` is sent on with, its query `query`
/// or, with none, the client's. With a query of the caller's, the answer is
/// read here: the client's `Accept` and `Accept-Encoding` are dropped too.
fn head(
    base: &str,
    req: &Request<'_>,
    query: Option<&str>,
) -> Result<http::request::Builder, Failed> {
    let own = query.is_none();
    let target = target(base, req.raw_path(), query.unwrap_or(req.raw_query()))?;
    let mut builder = http::Request::builder()
        .method(req.method().as_str())
        .uri(target);
    let mut connection_named: Vec<String> = Vec::new();
    for (name, value) in req.headers() {
        if name.eq_ignore_ascii_case("connection") {
            connection_named.extend(value.split(',').map(|t| t.trim().to_ascii_lowercase()));
        }
    }
    for (name, value) in req.headers() {
        let lower = name.to_ascii_lowercase();
        if HOP_BY_HOP.contains(&lower.as_str())
            || lower.starts_with("proxy-")
            || connection_named.contains(&lower)
            || forgeable(&lower)
            // The body goes on as it was read: a gzip or deflate body was
            // inflated on the way in.
            || lower == "content-encoding"
            || (!own && (lower == "accept" || lower == "accept-encoding"))
        {
            continue;
        }
        builder = builder.header(name, value);
    }
    if let Some(host) = req.header("host") {
        builder = builder.header("x-forwarded-host", host);
    }
    Ok(builder.header("x-forwarded-proto", "http"))
}

/// An upstream's answer, not yet relayed.
pub(crate) type Answer = http::Response<ureq::Body>;

/// Why a request was not relayed.
#[derive(Debug)]
pub(crate) enum Failed {
    /// Nothing was sent: the next upstream may be tried.
    Connect(String),
    /// The request's target is not a path, or not one a URI holds: nothing
    /// was sent.
    Target(String),
    Timeout,
    TooLarge,
    Other(String),
}

fn classify(e: &ureq::Error) -> Failed {
    use io::ErrorKind::{AddrNotAvailable, ConnectionRefused, NotFound};
    use ureq::Timeout::{Connect, Resolve};
    match e {
        ureq::Error::HostNotFound | ureq::Error::ConnectionFailed => Failed::Connect(e.to_string()),
        // A TLS handshake that failed: nothing was sent.
        ureq::Error::Rustls(_) => Failed::Connect(e.to_string()),
        ureq::Error::Timeout(Connect | Resolve) => Failed::Connect(e.to_string()),
        ureq::Error::Timeout(_) => Failed::Timeout,
        ureq::Error::Io(io)
            if matches!(io.kind(), ConnectionRefused | NotFound | AddrNotAvailable) =>
        {
            Failed::Connect(e.to_string())
        }
        other => Failed::Other(other.to_string()),
    }
}

/// `base`'s scheme and authority with `path` and `query`. The authority is
/// always `base`'s: a target that is not a path (`@host/x`, `host:1/x`) is
/// refused, never joined onto it.
fn target(base: &str, path: &str, query: &str) -> Result<http::Uri, Failed> {
    if !path.starts_with('/') {
        return Err(Failed::Target(
            "the request target is not a path".to_owned(),
        ));
    }
    let base: http::Uri = base
        .parse()
        .map_err(|e: http::uri::InvalidUri| Failed::Other(e.to_string()))?;
    let (Some(scheme), Some(authority)) = (base.scheme_str(), base.authority()) else {
        return Err(Failed::Other("the upstream is not an origin".to_owned()));
    };
    let path_and_query = if query.is_empty() {
        // ALLOC: one target a relayed request, bounded by the request line.
        path.to_owned()
    } else {
        // ALLOC: one target a relayed request, bounded by the request line.
        format!("{path}?{query}")
    };
    http::Uri::builder()
        .scheme(scheme)
        .authority(authority.as_str())
        .path_and_query(path_and_query)
        .build()
        .map_err(|e| Failed::Target(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::{Failed, HOP_HEADER, forgeable, target};

    #[test]
    fn a_clients_hop_marker_is_never_passed_on() {
        assert!(forgeable(HOP_HEADER));
        assert!(forgeable("x-forwarded-for"));
        assert!(!forgeable("authorization"));
    }

    #[test]
    fn the_authority_is_always_the_upstreams() {
        let uri = target("http://10.0.0.1:9200", "/a/_search", "q=x").expect("uri");
        assert_eq!(uri.to_string(), "http://10.0.0.1:9200/a/_search?q=x");
        assert_eq!(
            target("http://10.0.0.1:9200", "//evil:1/x", "")
                .expect("uri")
                .authority()
                .map(|a| a.as_str()),
            Some("10.0.0.1:9200")
        );
        for path in ["@169.254.169.254/latest", "evil:80/x", "", "*"] {
            assert!(
                matches!(
                    target("http://10.0.0.1:9200", path, ""),
                    Err(Failed::Target(_))
                ),
                "{path}"
            );
        }
        assert!(matches!(
            target("http://10.0.0.1:9200", "/a b", ""),
            Err(Failed::Target(_))
        ));
    }
}
