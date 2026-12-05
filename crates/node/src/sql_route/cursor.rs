//! Cursors that hold no server state: the statement and how far a client has read.
//!
//! A page is the statement run again, its result cut to the page. A cursor
//! names the statement, the page size and the offset, in hex, so nothing is
//! kept between requests and any node can serve the next page. The statement is
//! parsed, authorised and planned again on every page, so a cursor grants
//! nothing the statement itself would not.

use oss_query::Error;
use serde_json::{Value, json};

/// One SQL request body: the statement, and where a cursor left off.
pub(super) struct Request0 {
    pub(super) text: String,
    /// The rows a page holds; 0 for the whole result.
    pub(super) fetch: usize,
    /// The rows of the result already sent.
    pub(super) offset: usize,
    /// The request carried a cursor rather than a statement.
    pub(super) cursor: bool,
}

/// A request body: `{"query": "...", "fetch_size"?}` or `{"cursor": "..."}`.
pub(super) fn request_of(body: &[u8]) -> Result<Request0, Error> {
    let v: Value =
        serde_json::from_slice(body).map_err(|e| Error::syntax("request body", e.column()))?;
    if let Some(cursor) = v.get("cursor") {
        return decode(cursor.as_str().unwrap_or_default());
    }
    // Neither is applied to the statement here, so answering without it
    // would return rows the caller excluded.
    if v.get("filter").is_some_and(|f| !f.is_null()) {
        return Err(Error::unsupported(
            "the request body [filter] is not supported; put the condition in the WHERE clause",
        ));
    }
    if v.get("parameters")
        .is_some_and(|p| !p.is_null() && p.as_array().is_none_or(|a| !a.is_empty()))
    {
        return Err(Error::unsupported(
            "the request body [parameters] is not supported; write the values into the statement",
        ));
    }
    let fetch = match v.get("fetch_size") {
        None | Some(Value::Null) => 0,
        Some(n) => n
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| Error::syntax("request body has an invalid [fetch_size]", 0))?,
    };
    v.get("query")
        .and_then(Value::as_str)
        .map(|text| Request0 {
            text: text.to_owned(),
            fetch,
            offset: 0,
            cursor: false,
        })
        .ok_or_else(|| Error::syntax("request body has no [query]", 0))
}

const PREFIX: &str = "d:";

/// The cursor for the page that follows `page`'s, and the rows of `page`.
pub(super) fn window(all: Vec<Vec<Value>>, page: &Request0) -> (Vec<Vec<Value>>, Option<String>) {
    let end = page.offset.saturating_add(page.fetch);
    let more = end < all.len();
    let rows: Vec<Vec<Value>> = all
        .into_iter()
        .skip(page.offset)
        .take(page.fetch)
        // ALLOC: one row of the page, at most `fetch_size` and the row cap.
        .collect();
    let cursor = more.then(|| encode(&page.text, page.fetch, end));
    (rows, cursor)
}

fn encode(text: &str, fetch: usize, offset: usize) -> String {
    let body = json!({"q": text, "f": fetch, "o": offset}).to_string();
    let mut out = String::from(PREFIX);
    for b in body.bytes() {
        out.push(char::from(HEX[usize::from(b >> 4)]));
        out.push(char::from(HEX[usize::from(b & 15)]));
    }
    out
}

const HEX: &[u8; 16] = b"0123456789abcdef";

/// The request a cursor stands for.
pub(super) fn decode(cursor: &str) -> Result<Request0, Error> {
    let bad = || Error::syntax("request body has an invalid [cursor]", 0);
    let hex = cursor.strip_prefix(PREFIX).ok_or_else(bad)?;
    if hex.len() % 2 != 0 {
        return Err(bad());
    }
    let digit = |c: u8| {
        char::from(c)
            .to_digit(16)
            .and_then(|d| u8::try_from(d).ok())
    };
    let bytes: Option<Vec<u8>> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| Some(digit(p[0])?.checked_shl(4)? | digit(p[1])?))
        // ALLOC: the decoded cursor, at most half its hex, bounded by the request body.
        .collect();
    let v: Value = serde_json::from_slice(&bytes.ok_or_else(bad)?).map_err(|_| bad())?;
    let number = |k: &str| {
        v.get(k)
            .and_then(Value::as_u64)
            .and_then(|n| usize::try_from(n).ok())
    };
    Ok(Request0 {
        text: v
            .get("q")
            .and_then(Value::as_str)
            .ok_or_else(bad)?
            .to_owned(),
        fetch: number("f").filter(|f| *f > 0).ok_or_else(bad)?,
        offset: number("o").ok_or_else(bad)?,
        cursor: true,
    })
}

/// `text`, a `jdbc` answer, with the `cursor` member written after the schema, as
/// the plugin writes it. `total` stays the rows of this page, as the plugin's does.
pub(super) fn attach(text: &str, cursor: &str) -> String {
    let marker = ",\"datarows\":[";
    let Some(at) = text.find(marker) else {
        return text.to_owned();
    };
    format!(
        "{}\"cursor\":\"{cursor}\",{}",
        &text[..=at],
        &text[at.saturating_add(1)..]
    )
}
