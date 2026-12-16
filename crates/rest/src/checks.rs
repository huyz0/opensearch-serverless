//! The checks a request passes before its handler runs: framing and
//! expectation, content type, the URI as Java would parse it, and the query
//! parameters the route takes.

use std::borrow::Cow;
use std::collections::BTreeSet;

use oss_mem::MemoryBudget;

use crate::body::{Body, BodyBuffer, Chunk, Framing};
use crate::body_encoding::Encoding;
use crate::config::ServerConfig;
use crate::error::{Exception, RestError};
use crate::head::{Head, Version};
use crate::inbound::Source;
use crate::params;
use crate::query::{QueryParams, decode_component};
use crate::router::{PathParam, Route};

/// Query parameters every route takes: they only change how a response is
/// formatted. `pretty` indentation and `human` units are not applied yet,
/// `error_trace` adds nothing (stock adds a Java stack trace to an error, and
/// there is none to add), `filter_path` filters a JSON answer, and
/// `format` can select the default JSON response. `auth_type` is read by the
/// security guard, which takes `anonymous` as a request for anonymous login.
pub(crate) const GLOBAL_PARAMS: [&str; 6] = [
    "pretty",
    "human",
    "error_trace",
    "filter_path",
    "format",
    "auth_type",
];

/// What the checks before the handler decided.
pub(crate) struct Plan {
    pub(crate) framing: Framing,
    pub(crate) encoding: Encoding,
    pub(crate) expect_continue: bool,
}

impl Plan {
    /// The request's body, framed and coded as the head said.
    pub(crate) fn body<'a>(
        &self,
        src: &'a mut dyn Source,
        buffer: Option<BodyBuffer>,
        c: &ServerConfig,
        budget: &'a MemoryBudget,
    ) -> Body<'a> {
        Body::new(
            src,
            self.framing,
            buffer,
            c.max_content_length,
            c.max_header_bytes,
            budget,
        )
        .with_encoding(self.encoding)
    }
}

/// Checks that the path parameters decode, and refuses query parameters the
/// route does not take.
pub(crate) fn check_params(
    params: &mut QueryParams,
    bound: &[PathParam],
    route: &Route,
    path: &str,
    query: &str,
) -> Result<(), RestError> {
    for (_, r) in bound {
        decode_component(&path[r.clone()], false)?;
    }
    params.parse(query, path)?;
    if route.defers_query_check() {
        return check_response_format(params, route, query);
    }
    check_allowed(params, route, path, query, &[])
}

/// Refuses every parameter outside the effective allowlist in one response.
pub(crate) fn check_allowed(
    params: &QueryParams,
    route: &Route,
    path: &str,
    query: &str,
    excluded: &[&str],
) -> Result<(), RestError> {
    let accepted =
        |n: &str| !excluded.contains(&n) && (route.accepts(n) || GLOBAL_PARAMS.contains(&n));
    if params.names(query).all(|n| accepted(&n)) {
        return check_response_format(params, route, query);
    }
    // ALLOC: error path; at most `max_query_params` names.
    let names: Vec<_> = params.names(query).filter(|n| !accepted(n)).collect();
    let invalids: BTreeSet<&str> = names.iter().map(AsRef::as_ref).collect();
    let shown = decode_component(path, false).unwrap_or(Cow::Borrowed(path));
    Err(params::unrecognized(
        &shown,
        &invalids,
        route
            .candidates()
            .chain(GLOBAL_PARAMS)
            .filter(|n| !excluded.contains(n)),
    ))
}

/// Lets routes with format-specific responses choose their own format.
fn check_response_format(
    params: &QueryParams,
    route: &Route,
    query: &str,
) -> Result<(), RestError> {
    if route.accepts("format") {
        return Ok(());
    }
    // ALLOC: one format value bounded by the parsed query string.
    let Some(format) = params.get(query, "format") else {
        return Ok(());
    };
    if ["yaml", "cbor", "smile"]
        .iter()
        .any(|name| format.eq_ignore_ascii_case(name))
    {
        return Err(RestError::exception(
            501,
            Exception::new(
                "unsupported_response_format",
                // ALLOC: one error with the bounded format value.
                format!("response format [{format}] is not supported"),
            ),
        ));
    }
    Ok(())
}

/// Whether `java.net.URI` parses `target`: `RestController#handleBadRequest`
/// echoes the path only then, and answers "invalid uri has been requested"
/// otherwise, which keeps markup out of the error.
pub(crate) fn java_parses_uri(target: &str) -> bool {
    let b = target.as_bytes();
    let mut i = 0;
    while let Some(&c) = b.get(i) {
        let bad = c <= b' ' || c == 0x7f || b"\"<>\\^`{|}[]".contains(&c);
        if bad {
            return false;
        }
        if c == b'%' {
            let hex = |k: usize| b.get(k).is_some_and(u8::is_ascii_hexdigit);
            if !hex(i.saturating_add(1)) || !hex(i.saturating_add(2)) {
                return false;
            }
        }
        i = i.saturating_add(1);
    }
    true
}

/// The body's framing and expectation, refused where Netty refuses them.
pub(crate) fn plan(head: &Head, buf: &[u8], c: &ServerConfig) -> Result<Plan, RestError> {
    if head.headers(buf, "content-type").nth(1).is_some() {
        return Err(
            RestError::illegal_argument("only one Content-Type header should be provided")
                .closing(),
        );
    }
    let encoding = content_encoding(head, buf)?;
    let mut codings = head.headers(buf, "transfer-encoding");
    let te = codings.next();
    // One coding, chunked, is all that is served. A second header is
    // refused rather than read first-wins: a proxy reading the last value
    // would frame the body differently (RFC 9112 6.3).
    if codings.next().is_some() {
        return Err(RestError::illegal_argument("unsupported Transfer-Encoding").closing());
    }
    let mut lengths = head.headers(buf, "content-length");
    let framing = match (te, lengths.next()) {
        (Some(_), Some(_)) => {
            return Err(RestError::illegal_argument(
                "both Transfer-Encoding and Content-Length are set",
            )
            .closing());
        }
        (Some(te), None) => {
            if !te.trim().eq_ignore_ascii_case("chunked") || head.version == Version::Http10 {
                return Err(RestError::illegal_argument("unsupported Transfer-Encoding").closing());
            }
            Framing::Chunked(Chunk::Size)
        }
        (None, Some(first)) => {
            let n = parse_length(first)?;
            if lengths.any(|other| parse_length(other).ok() != Some(n)) {
                return Err(
                    RestError::illegal_argument("conflicting Content-Length values").closing(),
                );
            }
            if n > c.max_content_length {
                return Err(RestError::too_large());
            }
            if n == 0 {
                Framing::Empty
            } else {
                Framing::Length(n)
            }
        }
        (None, None) => Framing::Empty,
    };
    let expect_continue = match head.header(buf, "expect") {
        None => false,
        Some(v) if v.trim().eq_ignore_ascii_case("100-continue") => true,
        Some(_) => return Err(RestError::empty(417)),
    };
    Ok(Plan {
        framing,
        encoding,
        expect_continue: expect_continue && framing != Framing::Empty,
    })
}

/// The body's `Content-Encoding`: gzip, deflate or none. A list of codings,
/// a repeated header and any other coding are refused, as a client that
/// sent them expects its body to have been read as it sent it.
fn content_encoding(head: &Head, buf: &[u8]) -> Result<Encoding, RestError> {
    let mut values = head.headers(buf, "content-encoding");
    let Some(first) = values.next() else {
        return Ok(Encoding::Identity);
    };
    let parsed = if values.next().is_some() {
        None
    } else {
        Encoding::parse(first)
    };
    parsed.ok_or_else(|| {
        // ALLOC: error path; one header value.
        RestError::simple(
            415,
            format!("Content-Encoding [{}] is not supported", first.trim()),
        )
        .closing()
    })
}

fn parse_length(v: &str) -> Result<u64, RestError> {
    let v = v.trim();
    if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
        return Err(RestError::illegal_argument("invalid Content-Length").closing());
    }
    v.parse::<u64>().map_err(|_| RestError::too_large())
}

/// The body's media types this edge parses: JSON, and NDJSON for bulk.
/// OpenSearch also takes SMILE, YAML and CBOR; they are refused here with the
/// message OpenSearch gives a type it does not know.
pub(crate) fn content_type(head: &Head, buf: &[u8]) -> Result<(), RestError> {
    let mut values = head.headers(buf, "content-type").peekable();
    if values.peek().is_none() {
        return Err(RestError::simple(406, "Content-Type header is missing").closing());
    }
    // ALLOC: at most `max_headers` values, bounded by the header limit.
    let all: Vec<&str> = values.collect();
    let known = all.iter().all(|v| {
        let media = v.split(';').next().unwrap_or_default().trim();
        media.eq_ignore_ascii_case("application/json")
            || media.eq_ignore_ascii_case("application/x-ndjson")
    });
    if known {
        return Ok(());
    }
    // ALLOC: error path; the header values, bounded by the header limit.
    let joined = all.join(",");
    Err(RestError::simple(
        406,
        // ALLOC: error path; bounded by the request line or a fixed message.
        format!("Content-Type header [{joined}] is not supported"),
    )
    .closing())
}
