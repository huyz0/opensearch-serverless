//! `wrapper`: a query whose source is base64 inside the body, the way
//! Spring Data and other clients send a query they hold as a string.
//!
//! Ported from `WrapperQueryBuilder.fromXContent` and `doRewrite`
//! (server/src/main/java/org/opensearch/index/query/WrapperQueryBuilder.java)
//! at OpenSearch 3.10.0. OpenSearch rewrites the wrapper into the query it
//! holds before any shard sees it; here the held source is decoded and
//! parsed where the wrapper is read, so what comes back is that query and
//! nothing downstream knows there was a wrapper.
//!
//! The held source is recorded like a body: within what is left of the
//! request's recording limit, at the depth the wrapper sits, and charged to
//! the request's memory reservation before it is decoded, so neither nested
//! wrappers nor their sources reach past one body's bounds. A parse with
//! nothing to charge refuses the wrapper.

use oss_rest::json::{Limits, Tokenizer};

use crate::dsl::error::DslError;
use crate::dsl::query::{Query, parse_inner};
use crate::dsl::tokens::{Host, Kind, Parser, Recorder};
use crate::failure::Failure;

/// `WrapperQueryBuilder.fromXContent` then `doRewrite`: the parser is on the
/// wrapper's start, and ends on its end; the query held is returned.
pub fn parse(p: &mut Parser<'_>) -> Result<Query, DslError> {
    if p.next_token() != Some(Kind::FieldName) {
        return Err(DslError::parsing(p.location(), "[wrapper] query malformed"));
    }
    let field = p.text();
    if field != "query" {
        return Err(DslError::parsing(
            p.location(),
            // ALLOC: error path; one message.
            format!("[wrapper] query malformed, expected `query` but was {field}"),
        ));
    }
    let kind = p.next_token();
    if kind != Some(Kind::String) {
        return Err(not_binary(p, kind));
    }
    let Some(host) = p.host() else {
        return Err(DslError::unsupported("the [wrapper] query here"));
    };
    let text = p.text().as_bytes();
    // What the decoded source and its recording can take, charged before
    // either is allocated and given back once the held query is parsed.
    let decoded = (text.len() / 4).saturating_mul(3);
    let recording = Recorder::nested(p.remaining(), p.depth());
    let charge = decoded.saturating_add(recording.bytes_after(decoded));
    host.reserve(charge)?;
    let parsed = held_query(p, text, recording);
    host.release(charge);
    let query = parsed?;
    p.next_token();
    Ok(query)
}

/// The query `text` holds, decoded and recorded into `rec`.
fn held_query(p: &Parser<'_>, text: &[u8], rec: Recorder) -> Result<Query, DslError> {
    let Some(source) = base64_decode(text) else {
        return Err(DslError::parsing(
            p.location(),
            "[wrapper] failed to decode [query] as base64",
        ));
    };
    if source.is_empty() {
        return Err(DslError::illegal(
            "query source text cannot be null or empty",
        ));
    }
    parse_source(&source, rec, p.depth(), p.host())
}

/// Jackson's refusal to read a token other than a string as binary, with
/// Jackson's own name for the token.
fn not_binary(p: &Parser<'_>, kind: Option<Kind>) -> DslError {
    let name = match kind {
        Some(Kind::Number) if p.text().contains(['.', 'e', 'E']) => "VALUE_NUMBER_FLOAT",
        Some(Kind::Number) => "VALUE_NUMBER_INT",
        Some(Kind::Bool) if p.text() == "true" => "VALUE_TRUE",
        Some(Kind::Bool) => "VALUE_FALSE",
        other => other.map_or("null", Kind::name),
    };
    DslError::Failure(Failure::plain(
        "json_parse_exception",
        // ALLOC: error path; one message.
        format!(
            "Current token ({name}) not VALUE_STRING or VALUE_EMBEDDED_OBJECT, can not access as binary"
        ),
    ))
}

/// `doRewrite`: the held source parsed as a query, recorded into `rec` at
/// `depth` containers deep, leaning on the outer parse's `host`.
fn parse_source(
    source: &[u8],
    mut rec: Recorder,
    depth: usize,
    host: Option<Host<'_>>,
) -> Result<Query, DslError> {
    // `XContentFactory.xContentType`: JSON is the source whose first
    // non-blank byte opens an object. SMILE, YAML and CBOR sources are
    // OpenSearch's too, but this node reads JSON bodies only.
    let first = source.iter().find(|b| !b.is_ascii_whitespace());
    if first != Some(&b'{') {
        return Err(DslError::unsupported(
            "a [wrapper] query source that is not JSON",
        ));
    }
    let defaults = Limits::default();
    let mut tokenizer = Tokenizer::new(Limits {
        string_chunk: 4096,
        // The body's own bound on nesting, less what encloses the wrapper.
        max_depth: defaults.max_depth.saturating_sub(depth),
        ..defaults
    });
    tokenizer.feed(source, &mut rec)?;
    tokenizer.finish(&mut rec)?;
    let mut inner = match host {
        // Rebuilt so its fields take this recording's shorter lifetime.
        Some(h) => rec.parser_hosted(Host {
            host: h.host,
            lookups: h.lookups,
        }),
        None => rec.parser(),
    };
    parse_inner(&mut inner)
}

/// The bytes of standard padded base64 `text`, as Jackson's
/// `_decodeBase64` reads its `MIME-NO-LINEFEEDS` variant: blanks (any byte
/// up to a space) are skipped between groups of four, a group may end in
/// padding, and a last group without its padding is refused. `None` when it
/// is not base64.
// ARITH: every shift is of a value under 2^24 by 6 bits at most; `filled` stays under 4.
#[allow(clippy::arithmetic_side_effects)]
fn base64_decode(text: &[u8]) -> Option<Vec<u8>> {
    let value = |c: u8| -> Option<u32> {
        match c {
            b'A'..=b'Z' => Some(u32::from(c - b'A')),
            b'a'..=b'z' => Some(u32::from(c - b'a') + 26),
            b'0'..=b'9' => Some(u32::from(c - b'0') + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    // ALLOC: three bytes for every four of the text, charged to the request before it is decoded.
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    let (mut group, mut filled, mut pad) = (0u32, 0usize, 0usize);
    for &c in text {
        if filled == 0 && c <= b' ' {
            continue;
        }
        if c == b'=' {
            // Padding only in a group's last two places, and only to its end.
            if filled < 2 {
                return None;
            }
            pad += 1;
        } else if pad > 0 {
            return None;
        } else {
            group = (group << 6) | value(c)?;
        }
        filled += 1;
        if filled == 4 {
            group <<= 6 * u32::try_from(pad).ok()?;
            out.extend_from_slice(group.to_be_bytes().get(1..4 - pad)?);
            (group, filled, pad) = (0, 0, 0);
        }
    }
    (filled == 0).then_some(out)
}

#[cfg(test)]
#[path = "wrapper_tests.rs"]
mod tests;
