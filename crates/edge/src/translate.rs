//! HTTP/2 request to HTTP/1.1 head: the checks and the rewrite.

use bytes::{BufMut, BytesMut};
use http::header::{
    CONNECTION, CONTENT_LENGTH, COOKIE, EXPECT, HOST, TE, TRANSFER_ENCODING, UPGRADE,
};
use http::{HeaderMap, Method};

/// Why a request is refused before it reaches the HTTP/1.1 server.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The request is malformed: 400.
    Malformed(&'static str),
    /// The rewritten head is over the HTTP/1.1 limits: 431.
    TooLarge,
}

/// The request target, if it is acceptable origin-form (or `*` for `OPTIONS`).
pub fn valid_target(target: &str, method: &Method) -> bool {
    if target == "*" {
        return *method == Method::OPTIONS;
    }
    target.starts_with('/') && target.bytes().all(|b| b > 0x20 && b < 0x7f && b != b'#')
}

/// Whether each incoming data piece is an independent Streaming Bulk input.
pub(crate) fn streaming_bulk(method: &Method, target: &str) -> bool {
    if !matches!(*method, Method::POST | Method::PUT) {
        return false;
    }
    let path = target.split_once('?').map_or(target, |(path, _)| path);
    let path = path.trim_end_matches('/');
    if path == "/_bulk/stream" {
        return true;
    }
    path.strip_prefix('/')
        .and_then(|path| path.strip_suffix("/_bulk/stream"))
        .is_some_and(|index| !index.is_empty() && !index.contains('/'))
}

/// The declared body length: `Ok(None)` when absent, an error when repeated or not a number.
pub fn declared_length(headers: &HeaderMap) -> Result<Option<u64>, Refusal> {
    let mut values = headers.get_all(CONTENT_LENGTH).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(Refusal::Malformed("more than one content-length"));
    }
    first
        .to_str()
        .ok()
        .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|s| s.parse().ok())
        .map(Some)
        .ok_or(Refusal::Malformed("content-length is not a number"))
}

/// The header the server reads a verified client certificate's name from.
const SUBJECT_HEADER: &str = "x-oss-client-dn";

/// The header holding the secret that vouches for it.
const SECRET_HEADER: &str = "x-oss-client-secret";

/// Everything the head needs from a request.
pub struct Head<'a> {
    /// The method.
    pub method: &'a Method,
    /// The path and query.
    pub target: &'a str,
    /// The `:authority`, which wins over `host`.
    pub authority: Option<&'a str>,
    /// The request headers.
    pub headers: &'a HeaderMap,
    /// The declared length, if any.
    pub length: Option<u64>,
    /// Whether the stream ends with the headers.
    pub end_of_stream: bool,
    /// A verified client certificate's name and the secret that vouches for it, for the two headers the server reads.
    pub trusted: Option<(&'a str, &'a str)>,
}

/// Writes the HTTP/1.1 head for `head`; `Connection: close`, so a stream is one connection.
///
/// # Errors
///
/// [`Refusal`] when the request is malformed or the head is over the limits.
pub fn write_head(
    head: &Head<'_>,
    max_line: usize,
    max_headers: usize,
) -> Result<BytesMut, Refusal> {
    if !valid_target(head.target, head.method) {
        return Err(Refusal::Malformed("invalid request target"));
    }
    if let Some(te) = head.headers.get(TE)
        && te.as_bytes() != b"trailers"
    {
        return Err(Refusal::Malformed("te other than trailers"));
    }
    // ALLOC: one head per stream, at most the HTTP/1.1 limits (checked below).
    let mut out = BytesMut::with_capacity(512);
    out.put_slice(head.method.as_str().as_bytes());
    out.put_u8(b' ');
    out.put_slice(head.target.as_bytes());
    out.put_slice(b" HTTP/1.1\r\n");
    if out.len() > max_line.saturating_add(2) {
        return Err(Refusal::TooLarge);
    }
    let after_line = out.len();
    let host = head
        .authority
        .or_else(|| head.headers.get(HOST).and_then(|h| h.to_str().ok()));
    if let Some(host) = host {
        out.put_slice(b"host: ");
        out.put_slice(host.as_bytes());
        out.put_slice(b"\r\n");
    }
    out.put_slice(b"connection: close\r\n");
    for (name, value) in head.headers {
        if name == HOST
            || name == CONNECTION
            || name == CONTENT_LENGTH
            || name == TRANSFER_ENCODING
            || name == UPGRADE
            || name == TE
            || name == EXPECT
            || name == COOKIE
            || name.as_str() == "keep-alive"
            || name.as_str() == "proxy-connection"
            || name.as_str() == SUBJECT_HEADER
            || name.as_str() == SECRET_HEADER
        {
            continue;
        }
        out.put_slice(name.as_str().as_bytes());
        out.put_slice(b": ");
        out.put_slice(value.as_bytes());
        out.put_slice(b"\r\n");
    }
    // The two headers a client may not send are dropped above; only a verified certificate adds them.
    if let Some((subject, secret)) = head.trusted {
        for (name, value) in [(SUBJECT_HEADER, subject), (SECRET_HEADER, secret)] {
            out.put_slice(name.as_bytes());
            out.put_slice(b": ");
            out.put_slice(value.as_bytes());
            out.put_slice(b"\r\n");
        }
    }
    let mut cookies = head.headers.get_all(COOKIE).iter();
    if let Some(first) = cookies.next() {
        out.put_slice(b"cookie: ");
        out.put_slice(first.as_bytes());
        for next in cookies {
            out.put_slice(b"; ");
            out.put_slice(next.as_bytes());
        }
        out.put_slice(b"\r\n");
    }
    match head.length {
        // ALLOC: one length line per head, a few bytes.
        Some(n) => out.put_slice(format!("content-length: {n}\r\n").as_bytes()),
        None if head.end_of_stream => {
            if matches!(*head.method, Method::POST | Method::PUT | Method::PATCH) {
                out.put_slice(b"content-length: 0\r\n");
            }
        }
        None => out.put_slice(b"transfer-encoding: chunked\r\n"),
    }
    // The header block as the rest layer bounds it: every header line with
    // its line end, not the blank line that ends the head.
    if out.len().saturating_sub(after_line) > max_headers {
        return Err(Refusal::TooLarge);
    }
    out.put_slice(b"\r\n");
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http::{HeaderValue, header::HeaderName};

    fn head<'a>(m: &'a Method, headers: &'a HeaderMap, end: bool) -> Head<'a> {
        Head {
            method: m,
            target: "/a?b=c",
            authority: Some("example:9200"),
            headers,
            length: declared_length(headers).unwrap_or(None),
            end_of_stream: end,
            trusted: None,
        }
    }

    fn text(b: &BytesMut) -> String {
        String::from_utf8_lossy(b).into_owned()
    }

    // docs/specs/security-complete AC-53
    #[test]
    fn a_client_cannot_send_the_subject_headers_and_only_a_trusted_pair_is_added() {
        let mut headers = HeaderMap::new();
        for (name, value) in [
            ("x-oss-client-dn", "admin"),
            ("x-oss-client-secret", "guess"),
            ("x-other", "kept"),
        ] {
            headers.append(
                HeaderName::from_static(name),
                HeaderValue::from_static(value),
            );
        }
        headers.append(
            HeaderName::from_static("x-oss-client-dn"),
            HeaderValue::from_static("root"),
        );
        let m = Method::GET;
        let plain = text(&write_head(&head(&m, &headers, true), 4096, 4096).unwrap());
        assert!(!plain.contains("x-oss-client"), "{plain}");
        assert!(plain.contains("x-other: kept"), "{plain}");
        let mut vouched = head(&m, &headers, true);
        vouched.trusted = Some(("alice", "sek"));
        let sent = text(&write_head(&vouched, 4096, 4096).unwrap());
        assert_eq!(sent.matches("x-oss-client-dn").count(), 1, "{sent}");
        assert!(sent.contains("x-oss-client-dn: alice\r\n"), "{sent}");
        assert!(sent.contains("x-oss-client-secret: sek\r\n"), "{sent}");
        assert!(!sent.contains("admin") && !sent.contains("guess"), "{sent}");
        // The two added headers count against the head bound.
        assert!(write_head(&vouched, 4096, 20).is_err());
    }

    #[test]
    fn targets_are_origin_form_only() {
        let get = Method::GET;
        for good in ["/", "/a/b?c=d%20e"] {
            assert!(valid_target(good, &get), "{good}");
        }
        for bad in [
            "",
            "a",
            "/a b",
            "/a#f",
            "/a\u{7f}",
            "/é",
            "/a\r\nx",
            "http://x/",
            "*",
        ] {
            assert!(!valid_target(bad, &get), "{bad:?}");
        }
        assert!(valid_target("*", &Method::OPTIONS));
    }

    /// The bound counts each header line with its line end and not the
    /// blank line, as the rest layer's scan does: a block of exactly the
    /// bound passes and one byte less refuses.
    #[test]
    fn the_header_bound_is_inclusive_and_counts_what_rest_counts() {
        let mut h = HeaderMap::new();
        h.insert(
            HeaderName::from_static("x-opaque-id"),
            HeaderValue::from_static("7"),
        );
        let m = Method::GET;
        let whole = write_head(&head(&m, &h, true), 4096, 16384).expect("head");
        let line = "GET /a?b=c HTTP/1.1\r\n".len();
        let block = whole.len() - line - 2;
        let text = text(&whole);
        assert!(text[line..].ends_with("\r\n\r\n"), "{text}");
        assert_eq!(
            write_head(&head(&m, &h, true), 4096, block).expect("at the bound"),
            whole
        );
        assert!(matches!(
            write_head(&head(&m, &h, true), 4096, block - 1),
            Err(Refusal::TooLarge)
        ));
    }

    #[test]
    fn authority_wins_and_connection_headers_go() {
        let mut h = HeaderMap::new();
        h.insert(HOST, HeaderValue::from_static("other"));
        h.insert(CONNECTION, HeaderValue::from_static("keep-alive"));
        h.insert(TRANSFER_ENCODING, HeaderValue::from_static("chunked"));
        h.insert(EXPECT, HeaderValue::from_static("100-continue"));
        h.insert(
            HeaderName::from_static("x-opaque-id"),
            HeaderValue::from_static("7"),
        );
        let m = Method::GET;
        let out = text(&write_head(&head(&m, &h, true), 4096, 16384).expect("head"));
        assert!(
            out.starts_with("GET /a?b=c HTTP/1.1\r\nhost: example:9200\r\nconnection: close\r\n")
        );
        assert!(out.contains("x-opaque-id: 7\r\n"));
        assert!(
            !out.contains("other")
                && !out.contains("keep-alive")
                && !out.contains("chunked")
                && !out.contains("100-continue")
        );
    }

    #[test]
    fn cookies_are_joined_and_bodies_are_framed() {
        let mut h = HeaderMap::new();
        h.append(COOKIE, HeaderValue::from_static("a=1"));
        h.append(COOKIE, HeaderValue::from_static("b=2"));
        let m = Method::POST;
        let out = text(&write_head(&head(&m, &h, false), 4096, 16384).expect("head"));
        assert!(out.contains("cookie: a=1; b=2\r\n"));
        assert!(out.contains("transfer-encoding: chunked\r\n"));
        let out = text(&write_head(&head(&m, &HeaderMap::new(), true), 4096, 16384).expect("head"));
        assert!(out.contains("content-length: 0\r\n"));
        let mut h = HeaderMap::new();
        h.insert(CONTENT_LENGTH, HeaderValue::from_static("12"));
        let out = text(&write_head(&head(&m, &h, false), 4096, 16384).expect("head"));
        assert!(out.contains("content-length: 12\r\n") && !out.contains("chunked"));
    }

    #[test]
    fn refusals() {
        let m = Method::GET;
        let mut h = HeaderMap::new();
        h.insert(TE, HeaderValue::from_static("gzip"));
        assert_eq!(
            write_head(&head(&m, &h, true), 4096, 16384).unwrap_err(),
            Refusal::Malformed("te other than trailers")
        );
        let mut h = HeaderMap::new();
        h.append(CONTENT_LENGTH, HeaderValue::from_static("1"));
        h.append(CONTENT_LENGTH, HeaderValue::from_static("1"));
        assert!(declared_length(&h).is_err());
        let mut h = HeaderMap::new();
        h.insert(CONTENT_LENGTH, HeaderValue::from_static("+1"));
        assert!(declared_length(&h).is_err());
        let mut h = HeaderMap::new();
        h.insert(
            HeaderName::from_static("x-big"),
            HeaderValue::from_str(&"v".repeat(200)).expect("value"),
        );
        assert_eq!(
            write_head(&head(&m, &h, true), 4096, 100).unwrap_err(),
            Refusal::TooLarge
        );
        let none = HeaderMap::new();
        let target = format!("/{}", "a".repeat(5000));
        let long = Head {
            target: &target,
            ..head(&m, &none, true)
        };
        assert_eq!(
            write_head(&long, 4096, 16384).unwrap_err(),
            Refusal::TooLarge
        );
    }
}
