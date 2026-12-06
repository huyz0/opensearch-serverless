//! The seam a plugin calls out through: `egress`, one HTTP POST to a host
//! its manifest named and the policy granted (docs/specs/plugin-system,
//! Host API 1.0).
//!
//! The answer is the target's status code and nothing else: a plugin cannot
//! read what an internal service sent back. [`EgressSink`] is the node's
//! side, which holds the address rules, the time and body bounds and the
//! concurrency limit; [`EgressBackend`] checks the URL's host against the
//! plugin's grants, then serves the call from the sink and hands every other
//! operation to the backend behind it.

use std::sync::Arc;

use crate::capability::Capability;
use crate::host::{Backend, HostError, Who};
use crate::rest::CodecError;

const VERSION: u8 = 1;
/// The most bytes of a URL.
pub const MAX_URL_BYTES: usize = 2048;
/// The most headers of one call.
pub const MAX_HEADERS: usize = 16;
/// The most bytes of a header's name or value.
pub const MAX_HEADER_BYTES: usize = 8192;
/// The most bytes of a body.
pub const MAX_BODY_BYTES: usize = 1 << 20;

/// One POST.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Post {
    /// The URL, `http` or `https`.
    pub url: String,
    /// Header names and values.
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

/// The node's side of `egress`.
pub trait EgressSink: Send + Sync {
    /// Posts `post`, answering the target's HTTP status.
    ///
    /// # Errors
    ///
    /// Why the call was not made or did not finish: a target the address
    /// rules refuse is `Denied`, a full queue `Budget`, a timeout or a
    /// refused connection `Unavailable`.
    fn post(&self, post: &Post) -> Result<u16, HostError>;
}

fn put_u16(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&u16::try_from(n).unwrap_or(u16::MAX).to_le_bytes());
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_u16(out, s.len());
    out.extend_from_slice(s.as_bytes());
}

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], CodecError> {
    if bytes.len() < n {
        return Err(CodecError::Short);
    }
    let (head, rest) = bytes.split_at(n);
    *bytes = rest;
    Ok(head)
}

fn get_u16(bytes: &mut &[u8]) -> Result<usize, CodecError> {
    let b = take(bytes, 2)?;
    Ok(usize::from(u16::from_le_bytes([
        b.first().copied().unwrap_or(0),
        b.get(1).copied().unwrap_or(0),
    ])))
}

fn get_str(bytes: &mut &[u8], max: usize) -> Result<String, CodecError> {
    let n = get_u16(bytes)?;
    if n > max {
        return Err(CodecError::Bound);
    }
    // ALLOC: at most `max` bytes, checked above.
    std::str::from_utf8(take(bytes, n)?)
        .map(str::to_owned)
        .map_err(|_| CodecError::Text)
}

/// A call's bytes.
pub fn encode_post(p: &Post) -> Vec<u8> {
    // ALLOC: one call's bytes, bounded by the point's ceiling on the host.
    let mut out = vec![VERSION];
    put_str(&mut out, &p.url);
    out.push(u8::try_from(p.headers.len()).unwrap_or(u8::MAX));
    for (name, value) in &p.headers {
        put_str(&mut out, name);
        put_str(&mut out, value);
    }
    out.extend_from_slice(
        &u32::try_from(p.body.len())
            .unwrap_or(u32::MAX)
            .to_le_bytes(),
    );
    out.extend_from_slice(&p.body);
    out
}

/// A call from bytes.
///
/// # Errors
///
/// Bytes that are not a call, or one over a ceiling.
pub fn decode_post(bytes: &[u8]) -> Result<Post, CodecError> {
    let mut i = bytes;
    if take(&mut i, 1)?.first().copied() != Some(VERSION) {
        return Err(CodecError::Version);
    }
    let url = get_str(&mut i, MAX_URL_BYTES)?;
    let n = usize::from(take(&mut i, 1)?.first().copied().unwrap_or(0));
    if n > MAX_HEADERS {
        return Err(CodecError::Bound);
    }
    // ALLOC: at most MAX_HEADERS headers, checked above.
    let mut headers = Vec::with_capacity(n);
    for _ in 0..n {
        let name = get_str(&mut i, MAX_HEADER_BYTES)?;
        let value = get_str(&mut i, MAX_HEADER_BYTES)?;
        headers.push((name, value));
    }
    let mut a = [0_u8; 4];
    a.copy_from_slice(take(&mut i, 4)?);
    let len = u32::from_le_bytes(a) as usize;
    if len > MAX_BODY_BYTES {
        return Err(CodecError::Bound);
    }
    // ALLOC: at most MAX_BODY_BYTES, checked above.
    let body = take(&mut i, len)?.to_vec();
    if !i.is_empty() {
        return Err(CodecError::Trailing);
    }
    Ok(Post { url, headers, body })
}

/// An answer's bytes: the status.
pub fn encode_status(status: u16) -> Vec<u8> {
    let [a, b] = status.to_le_bytes();
    vec![VERSION, a, b]
}

/// An answer from bytes.
///
/// # Errors
///
/// Bytes that are not an answer.
pub fn decode_status(bytes: &[u8]) -> Result<u16, CodecError> {
    match bytes {
        [VERSION, a, b] => Ok(u16::from_le_bytes([*a, *b])),
        [VERSION, ..] if bytes.len() < 3 => Err(CodecError::Short),
        [VERSION, ..] => Err(CodecError::Trailing),
        _ => Err(CodecError::Version),
    }
}

/// The host of an `http` or `https` URL, lower case, or none when the URL
/// is another scheme, names no host, or carries userinfo.
fn host_of(url: &str) -> Option<String> {
    if url.bytes().any(|b| b <= b' ' || b == b'\\' || b == 0x7f) {
        return None;
    }
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let authority = rest.split(['/', '?', '#']).next()?;
    if authority.contains('@') || authority.starts_with('[') {
        return None;
    }
    let host = authority.split(':').next()?;
    (!host.is_empty()).then(|| host.trim_end_matches('.').to_ascii_lowercase())
}

/// Serves `egress` from an [`EgressSink`] and every other operation from
/// `rest`.
pub struct EgressBackend {
    sink: Arc<dyn EgressSink>,
    rest: Arc<dyn Backend>,
}

impl EgressBackend {
    /// A backend calling out through `sink`, deferring the rest to `rest`.
    pub fn new(sink: Arc<dyn EgressSink>, rest: Arc<dyn Backend>) -> Self {
        Self { sink, rest }
    }
}

impl Backend for EgressBackend {
    fn supports(&self, capability: &Capability) -> bool {
        matches!(capability, Capability::Egress(_)) || self.rest.supports(capability)
    }

    fn call(&self, who: &Who<'_>, op: &str, input: &[u8]) -> Result<Vec<u8>, HostError> {
        if op != "egress" {
            return self.rest.call(who, op, input);
        }
        let post = decode_post(input).map_err(|_| HostError::Invalid)?;
        let host = host_of(&post.url).ok_or(HostError::Invalid)?;
        let granted = who.grants.iter().any(|g| {
            matches!(g, Capability::Egress(h) if h.trim_end_matches('.').eq_ignore_ascii_case(&host))
        });
        if !granted {
            return Err(HostError::Denied);
        }
        Ok(encode_status(self.sink.post(&post)?))
    }
}
