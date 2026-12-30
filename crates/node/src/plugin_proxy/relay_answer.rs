//! The relay of an upstream's answer back to the client, whole or after
//! the caller has looked at its first bytes; and a question whose answer
//! the caller reads.

use std::io::{Read, Write};

use oss_rest::{Length, Request, Response, RestError};
use ureq::http;

use super::HOP_BY_HOP;

/// Writes the upstream's answer to the client: its status and headers, then
/// its body a chunk at a time.
pub(crate) fn relay(
    answer: http::Response<ureq::Body>,
    resp: &mut Response<'_>,
    chunk: &mut [u8],
) -> Result<(), RestError> {
    let (parts, body) = answer.into_parts();
    relay_after(&parts, &[], body.into_reader(), resp, chunk)
}

/// An answer's head and its first bytes, read by the caller to look at it.
#[allow(
    dead_code,
    reason = "its one caller, the stock member's REST forward, is built only with that mode"
)]
pub(crate) struct Peeked {
    pub(crate) parts: http::response::Parts,
    /// Its first bytes: all of it when within the bound asked, else the
    /// bound and one byte more.
    pub(crate) read: Vec<u8>,
    /// Whether that is all of it.
    pub(crate) whole: bool,
    rest: ureq::BodyReader<'static>,
}

/// Reads at most `most` bytes of `answer`'s body, to look at before it is
/// relayed or dropped.
///
/// # Errors
///
/// The upstream failing mid-answer.
#[allow(
    dead_code,
    reason = "its one caller, the stock member's REST forward, is built only with that mode"
)]
pub(crate) fn peek(answer: http::Response<ureq::Body>, most: usize) -> Result<Peeked, RestError> {
    let (parts, body) = answer.into_parts();
    let mut rest = body.into_reader();
    let limit = most.saturating_add(1);
    // ALLOC: at most `most` bytes and one more, the caller's bound, reserved by it.
    let mut read = vec![0u8; limit];
    let mut len = 0;
    while len < limit {
        let n = rest.read(&mut read[len..]).map_err(RestError::from)?;
        if n == 0 {
            break;
        }
        len = len.saturating_add(n);
    }
    read.truncate(len);
    let whole = len <= most;
    Ok(Peeked {
        parts,
        read,
        whole,
        rest,
    })
}

/// Relays an answer the caller has peeked at: its head, the bytes read,
/// then the rest.
///
/// # Errors
///
/// As [`relay`].
#[allow(
    dead_code,
    reason = "its one caller, the stock member's REST forward, is built only with that mode"
)]
pub(crate) fn relay_peeked(
    peeked: Peeked,
    resp: &mut Response<'_>,
    chunk: &mut [u8],
) -> Result<(), RestError> {
    relay_after(&peeked.parts, &peeked.read, peeked.rest, resp, chunk)
}

fn relay_after(
    parts: &http::response::Parts,
    read: &[u8],
    mut reader: impl Read,
    resp: &mut Response<'_>,
    chunk: &mut [u8],
) -> Result<(), RestError> {
    let mut content_type = None;
    // ALLOC: one entry a header of the answer, bounded by the upstream's head limit.
    let mut headers: Vec<(String, String)> = Vec::new();
    let named: Vec<String> = parts
        .headers
        .get_all("connection")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().to_ascii_lowercase())
        .collect();
    for (name, value) in &parts.headers {
        let lower = name.as_str();
        let Ok(value) = value.to_str() else { continue };
        if HOP_BY_HOP.contains(&lower)
            || lower.starts_with("proxy-")
            || named.iter().any(|n| n == lower)
        {
            continue;
        }
        if value.contains(['\r', '\n']) {
            continue;
        }
        if lower == "content-type" {
            content_type = Some(value.to_owned());
        } else {
            headers.push((lower.to_owned(), value.to_owned()));
        }
    }
    let length = parts
        .headers
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(Length::Chunked, Length::Known);
    let slice: Vec<(&str, &str)> = headers
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    let mut out = resp.start(
        parts.status.as_u16(),
        content_type.as_deref(),
        length,
        &slice,
    )?;
    if !read.is_empty() {
        out.write_all(read).map_err(RestError::from)?;
    }
    loop {
        let n = reader.read(chunk).map_err(RestError::from)?;
        if n == 0 {
            break;
        }
        out.write_all(&chunk[..n]).map_err(RestError::from)?;
    }
    out.finish()
}

/// Asks `base` `method path` with `body`, carrying `req`'s headers (its
/// credentials) and the hop marker `marker`, for an answer the caller reads
/// as plain JSON.
///
/// # Errors
///
/// As [`super::send_bytes`].
#[allow(
    dead_code,
    reason = "its one caller, a route node's slot divert, is built only on a full node"
)]
pub(crate) fn ask_marked(
    agent: &ureq::Agent,
    base: &str,
    req: &Request<'_>,
    (method, path, body): (&str, &str, &[u8]),
    marker: &str,
) -> Result<http::Response<ureq::Body>, super::Failed> {
    let mut head = super::head(base, req, Some(""))?;
    // The body is this node's JSON, whatever the client's was.
    if let Some(headers) = head.headers_mut() {
        headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static("application/json"),
        );
    }
    let request = head
        .method(method)
        .uri(super::target(base, path, "")?)
        .header(super::HOP_HEADER, marker)
        .header("accept", "application/json")
        .header("content-length", body.len())
        .body(body)
        .map_err(|e| super::Failed::Other(e.to_string()))?;
    agent.run(request).map_err(|e| super::classify(&e))
}

/// Reads an answer whole when it is at most `most` bytes: its bytes, and
/// whether that is all of it (else the first `most`, and the rest unread
/// but for one chunk). The buffer doubles as bytes arrive, never past
/// `most`, and is cut to its length at the end; while it grows the old half
/// is held beside it, so the caller reserves half as much again. The cut
/// relies on the allocator shrinking a block in place, as the system one
/// does.
///
/// # Errors
///
/// The answer failing mid-body.
#[allow(
    dead_code,
    reason = "its one caller, the slot forward, is built only with every role"
)]
pub(crate) fn read_capped(
    answer: http::Response<ureq::Body>,
    most: usize,
) -> Result<(Vec<u8>, bool), RestError> {
    const STEP: usize = 16 << 10;
    let mut rest = answer.into_body().into_reader();
    let mut chunk = [0u8; STEP];
    // ALLOC: doubles to at most `most`, reserved by the caller.
    let mut read: Vec<u8> = Vec::new();
    loop {
        let n = rest.read(&mut chunk).map_err(RestError::from)?;
        if n == 0 {
            break;
        }
        let need = read.len().saturating_add(n);
        if need > most {
            return Ok((read, false));
        }
        if need > read.capacity() {
            let want = read
                .capacity()
                .saturating_mul(2)
                .max(need)
                .max(STEP)
                .min(most);
            read.reserve_exact(want.saturating_sub(read.len()));
        }
        read.extend_from_slice(&chunk[..n]);
    }
    read.shrink_to_fit();
    Ok((read, true))
}

#[cfg(test)]
mod tests {
    use super::read_capped;

    fn answer(len: usize) -> http::Response<ureq::Body> {
        http::Response::new(ureq::Body::builder().data(vec![7u8; len]))
    }

    #[test]
    fn an_answer_is_read_whole_up_to_its_bound_and_never_held_past_it() {
        let most = 100_000;
        for len in [0, 1, 20_000, most] {
            let (read, whole) = read_capped(answer(len), most).unwrap();
            assert!(whole, "{len}");
            assert_eq!(read.len(), len);
            assert_eq!(read.capacity(), len);
        }
        for len in [most + 1, 3 * most] {
            let (read, whole) = read_capped(answer(len), most).unwrap();
            assert!(!whole, "{len}");
            assert!(read.capacity() <= most, "{len}: {}", read.capacity());
        }
        // At a power-of-two bound the last step grows to the bound, not past
        // it, and a whole answer holds exactly its bytes.
        let most = 1 << 20;
        for len in [most, most / 2 + 1, most - 1] {
            let (read, whole) = read_capped(answer(len), most).unwrap();
            assert!(whole, "{len}");
            assert_eq!(read.capacity(), len);
        }
        // A small answer holds a small buffer, not the bound.
        let (read, _) = read_capped(answer(10), most).unwrap();
        assert!(read.capacity() <= 16 << 10, "{}", read.capacity());
    }
}
