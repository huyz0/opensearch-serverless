//! The request head: request line and headers, parsed in place.
//!
//! The head is read into a per-worker buffer and parsed there: the method,
//! target and every header are ranges into it, so parsing allocates nothing.
//! The size limits are Netty's `HttpObjectDecoder` limits as OpenSearch sets
//! them (`http.max_initial_line_length` 4 KiB, `http.max_header_size`
//! 16 KiB, server/src/main/java/org/opensearch/http/HttpTransportSettings.java
//! at huyz0/OpenSearch@49f238ed), refused with 400 and the type and message of
//! Netty's `TooLongHttpLineException` and `TooLongHttpHeaderException`.
//! Like Netty, empty lines before the request line are skipped and a bare
//! `\n` ends a line.

use std::ops::Range;

use crate::error::{Exception, RestError};

/// The HTTP version of a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Version {
    /// `HTTP/1.0`: the connection closes after the response unless the
    /// client asks to keep it alive.
    Http10,
    /// `HTTP/1.1`: the connection stays open unless either side closes it.
    Http11,
}

/// A parsed request head; every field is a range into the buffer it was
/// parsed from.
#[derive(Debug)]
pub(crate) struct Head {
    pub(crate) method: Range<usize>,
    pub(crate) target: Range<usize>,
    pub(crate) version: Version,
    headers: Vec<(Range<usize>, Range<usize>)>,
    max_headers: usize,
}

impl Head {
    /// Removes the subject and secret headers from the head, so nothing
    /// that reads headers sees them, and returns the subject's value when
    /// `secret` is set, each header appeared once, and the secret matches.
    pub(crate) fn take_trusted(
        &mut self,
        buf: &[u8],
        secret: Option<&crate::trusted::TrustedSecret>,
    ) -> Option<Range<usize>> {
        let named =
            |r: &Range<usize>, name: &str| buf[r.clone()].eq_ignore_ascii_case(name.as_bytes());
        let mut subject = (0usize, None);
        let mut given = (0usize, None);
        for (n, v) in &self.headers {
            if named(n, crate::trusted::SUBJECT_HEADER) {
                subject = (subject.0.saturating_add(1), Some(v.clone()));
            } else if named(n, crate::trusted::SECRET_HEADER) {
                given = (given.0.saturating_add(1), Some(v.clone()));
            }
        }
        if subject.0 == 0 && given.0 == 0 {
            return None;
        }
        self.headers.retain(|(n, _)| {
            !named(n, crate::trusted::SUBJECT_HEADER) && !named(n, crate::trusted::SECRET_HEADER)
        });
        let (secret, (1, Some(s)), (1, Some(g))) = (secret?, subject, given) else {
            return None;
        };
        let text = std::str::from_utf8(&buf[g]).ok()?;
        (secret.matches(text) && std::str::from_utf8(&buf[s.clone()]).is_ok()).then_some(s)
    }
}

/// The head's limits.
#[derive(Clone, Copy, Debug)]
pub(crate) struct HeadLimits {
    pub(crate) max_initial_line: usize,
    pub(crate) max_header_bytes: usize,
}

/// What a scan of the bytes read so far found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Scan {
    /// The head is complete and ends before this offset.
    Complete(usize),
    /// More bytes are needed.
    Partial,
}

fn too_long_line(max: usize) -> RestError {
    // ALLOC: error path; a fixed message.
    let msg = format!("An HTTP line is larger than {max} bytes.");
    RestError::exception(400, Exception::new("too_long_http_line_exception", msg)).closing()
}

fn too_long_header(max: usize) -> RestError {
    // ALLOC: error path; a fixed message.
    let msg = format!("HTTP header is larger than {max} bytes.");
    RestError::exception(400, Exception::new("too_long_http_header_exception", msg)).closing()
}

fn bad(reason: &'static str) -> RestError {
    RestError::illegal_argument(reason).closing()
}

/// The length of leading empty lines, which Netty skips.
fn leading_blank(buf: &[u8]) -> usize {
    buf.iter()
        .take_while(|&&b| b == b'\r' || b == b'\n')
        .count()
}

/// Finds the end of the head in `buf`, or refuses a head past the limits.
pub(crate) fn scan(buf: &[u8], limits: &HeadLimits) -> Result<Scan, RestError> {
    let start = leading_blank(buf);
    let rest = &buf[start..];
    let Some(line_end) = memchr::memchr(b'\n', rest) else {
        if rest.len() > limits.max_initial_line {
            return Err(too_long_line(limits.max_initial_line));
        }
        return Ok(Scan::Partial);
    };
    if trim_cr(&rest[..line_end]).len() > limits.max_initial_line {
        return Err(too_long_line(limits.max_initial_line));
    }
    let headers_start = line_end.saturating_add(1);
    let mut pos = headers_start;
    loop {
        let Some(nl) = memchr::memchr(b'\n', &rest[pos..]) else {
            if rest.len().saturating_sub(headers_start) > limits.max_header_bytes {
                return Err(too_long_header(limits.max_header_bytes));
            }
            return Ok(Scan::Partial);
        };
        let line = trim_cr(&rest[pos..pos.saturating_add(nl)]);
        let next = pos.saturating_add(nl).saturating_add(1);
        if line.is_empty() {
            return Ok(Scan::Complete(start.saturating_add(next)));
        }
        if next.saturating_sub(headers_start) > limits.max_header_bytes {
            return Err(too_long_header(limits.max_header_bytes));
        }
        pos = next;
    }
}

/// Whether `value` is a legal header value: UTF-8 with no control byte but
/// tab. The ASCII check is vectorised and settles nearly every value; UTF-8
/// is validated only for one holding a byte above 0x7F.
fn valid_value(value: &[u8]) -> bool {
    !value.iter().any(|&b| b < 0x20 && b != b'\t')
        && (value.is_ascii() || std::str::from_utf8(value).is_ok())
}

fn trim_cr(line: &[u8]) -> &[u8] {
    line.strip_suffix(b"\r").unwrap_or(line)
}

fn is_token(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
}

fn offset(base: usize, r: Range<usize>) -> Range<usize> {
    base.saturating_add(r.start)..base.saturating_add(r.end)
}

impl Head {
    /// Room for `max_headers` headers, allocated once per worker.
    pub(crate) fn new(max_headers: usize) -> Self {
        Self {
            method: 0..0,
            target: 0..0,
            version: Version::Http11,
            // ALLOC: once per worker, `max_headers` pairs, reused per request.
            headers: Vec::with_capacity(max_headers),
            max_headers,
        }
    }

    /// Parses the complete head `buf[..end]` that [`scan`] found.
    pub(crate) fn parse(&mut self, buf: &[u8], end: usize) -> Result<(), RestError> {
        self.headers.clear();
        let start = leading_blank(buf);
        let head = &buf[start..end];
        let line_len = memchr::memchr(b'\n', head).unwrap_or(head.len());
        let line = trim_cr(&head[..line_len]);
        let mut parts = line.split(|&b| b == b' ');
        let (Some(method), Some(target), Some(version), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(bad("invalid HTTP request line"));
        };
        if method.is_empty() || !method.iter().all(|&b| is_token(b)) {
            return Err(bad("invalid HTTP method"));
        }
        if target.is_empty() || std::str::from_utf8(target).is_err() {
            return Err(bad("invalid HTTP request target"));
        }
        self.version = match version {
            b"HTTP/1.1" => Version::Http11,
            b"HTTP/1.0" => Version::Http10,
            _ => return Err(bad("unsupported HTTP version")),
        };
        let method_at = 0;
        let target_at = method.len().saturating_add(1);
        self.method = offset(start, method_at..method.len());
        self.target = offset(start, target_at..target_at.saturating_add(target.len()));
        let mut pos = line_len.saturating_add(1);
        while pos < head.len() {
            let nl = memchr::memchr(b'\n', &head[pos..]).unwrap_or(head.len().saturating_sub(pos));
            let line = trim_cr(&head[pos..pos.saturating_add(nl)]);
            let line_at = pos;
            pos = pos.saturating_add(nl).saturating_add(1);
            if line.is_empty() {
                break;
            }
            if line[0] == b' ' || line[0] == b'\t' {
                return Err(bad("obsolete header line folding is not supported"));
            }
            let Some(colon) = memchr::memchr(b':', line) else {
                return Err(bad("invalid HTTP header"));
            };
            let name = &line[..colon];
            if name.is_empty() || !name.iter().all(|&b| is_token(b)) {
                return Err(bad("invalid HTTP header name"));
            }
            let raw = &line[colon.saturating_add(1)..];
            let lead = raw.iter().take_while(|&&b| b == b' ' || b == b'\t').count();
            let trail = raw[lead..]
                .iter()
                .rev()
                .take_while(|&&b| b == b' ' || b == b'\t')
                .count();
            let value = &raw[lead..raw.len().saturating_sub(trail)];
            if !valid_value(value) {
                return Err(bad("invalid HTTP header value"));
            }
            if self.headers.len() == self.max_headers {
                return Err(too_many_headers(self.max_headers));
            }
            let value_at = colon.saturating_add(1).saturating_add(lead);
            self.headers.push((
                offset(start.saturating_add(line_at), 0..colon),
                offset(
                    start.saturating_add(line_at),
                    value_at..value_at.saturating_add(value.len()),
                ),
            ));
        }
        Ok(())
    }

    /// The first value of header `name`, compared case-insensitively.
    pub(crate) fn header<'b>(&self, buf: &'b [u8], name: &str) -> Option<&'b str> {
        self.headers(buf, name).next()
    }

    /// Every value of header `name` as raw bytes, in order.
    pub(crate) fn raw_values<'b, 'n>(
        &'n self,
        buf: &'b [u8],
        name: &'n str,
    ) -> impl Iterator<Item = &'b [u8]> + 'n
    where
        'b: 'n,
    {
        self.headers
            .iter()
            .filter(move |(n, _)| buf[n.clone()].eq_ignore_ascii_case(name.as_bytes()))
            .map(move |(_, v)| &buf[v.clone()])
    }

    /// Every value of header `name`, in order; one that is not UTF-8 is left out.
    pub(crate) fn headers<'b, 'n>(
        &'n self,
        buf: &'b [u8],
        name: &'n str,
    ) -> impl Iterator<Item = &'b str> + 'n
    where
        'b: 'n,
    {
        self.raw_values(buf, name).flat_map(std::str::from_utf8)
    }

    /// Every header as a name and value, in order; a value that is not
    /// UTF-8 is left out.
    pub(crate) fn all<'b>(&self, buf: &'b [u8]) -> impl Iterator<Item = (&'b str, &'b str)> {
        self.headers.iter().filter_map(move |(n, v)| {
            let name = std::str::from_utf8(&buf[n.clone()]).ok()?;
            let value = std::str::from_utf8(&buf[v.clone()]).ok()?;
            Some((name, value))
        })
    }

    /// How many headers the head has.
    #[cfg(test)]
    pub(crate) fn header_count(&self) -> usize {
        self.headers.len()
    }
}

fn too_many_headers(max: usize) -> RestError {
    // ALLOC: error path; a fixed message.
    let msg = format!("HTTP request has more than {max} headers.");
    RestError::exception(400, Exception::new("too_long_http_header_exception", msg)).closing()
}

#[cfg(test)]
#[path = "head_tests.rs"]
mod tests;
