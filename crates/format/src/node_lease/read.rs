//! A lease's plain field readers (text, integers, roles and the lenient
//! Rust-only flags) and the Java's string order.

use std::cmp::Ordering;

use crate::error::FormatError;
use crate::json::{Reader, Token};

pub(super) fn text(json: &mut Reader<'_>) -> Result<String, FormatError> {
    match json.expect_token()? {
        Token::Str(s) => Ok(s.into_owned()),
        _ => Err(json.error("a lease's text field is a string")),
    }
}

pub(super) fn int(json: &mut Reader<'_>) -> Result<i64, FormatError> {
    match json.expect_token()? {
        Token::Int(n) => Ok(n),
        _ => Err(json.error("a lease's number is an integer")),
    }
}

pub(super) fn roles(json: &mut Reader<'_>) -> Result<Vec<String>, FormatError> {
    if json.expect_token()? != Token::StartArray {
        return Err(json.error("roles is an array"));
    }
    // ALLOC: the lease's roles, bounded by MAX_LEASE_BYTES.
    let mut roles = Vec::new();
    loop {
        match json.expect_token()? {
            Token::EndArray => return Ok(roles),
            Token::Str(s) => roles.push(s.into_owned()),
            _ => return Err(json.error("a role is a string")),
        }
    }
}

/// A Rust-only flag: `true` sets it, any other value is skipped as unset.
pub(super) fn lenient_true(json: &mut Reader<'_>) -> Result<bool, FormatError> {
    let first = json.expect_token()?;
    let set = first == Token::Bool(true);
    json.skip_after(&first)?;
    Ok(set)
}

/// The Java's `String.compareTo`: by UTF-16 code unit, which differs from
/// byte order only between characters above U+FFFF and those from U+E000.
pub fn java_order(a: &str, b: &str) -> Ordering {
    // Equal strings, the common case for keys of one index, compare as bytes.
    if a == b {
        return Ordering::Equal;
    }
    a.encode_utf16().cmp(b.encode_utf16())
}
