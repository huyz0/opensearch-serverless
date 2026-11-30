//! The PPL `parse` command: named regex groups pulled out of a text field.

use regex::{Regex, RegexBuilder};
use serde_json::Value;

use crate::Error;

/// The most bytes a pattern may have.
const MAX_PATTERN: usize = 1024;
/// The most compiled bytes a pattern may use.
const MAX_COMPILED: usize = 1 << 20;
/// The internal call name of one group's extraction; no statement can spell it.
pub(crate) const CALL: &str = "parse:";

fn compile(pattern: &str) -> Result<Regex, Error> {
    if pattern.len() > MAX_PATTERN {
        return Err(Error::unsupported("a parse pattern over 1024 bytes"));
    }
    RegexBuilder::new(pattern)
        .size_limit(MAX_COMPILED)
        .dfa_size_limit(MAX_COMPILED)
        .build()
        .map_err(|_| Error::unsupported("this parse pattern is not supported"))
}

/// The named groups of `pattern` in order, or a refusal when it holds none or one is not
/// a letter followed by letters and digits, the names the plugin allows.
pub(crate) fn groups(pattern: &str) -> Result<Vec<String>, Error> {
    let names: Vec<String> = compile(pattern)?
        .capture_names()
        .flatten()
        .map(str::to_owned)
        .collect();
    let valid = |n: &str| {
        n.starts_with(|c: char| c.is_ascii_alphabetic())
            && n.chars().all(|c| c.is_ascii_alphanumeric())
    };
    if names.is_empty() || !names.iter().all(|n| valid(n)) {
        return Err(Error::unsupported(
            "a parse pattern needs named groups made of letters and digits",
        ));
    }
    Ok(names)
}

/// What group `group` of `pattern` captures in `value`: the empty string when the pattern
/// does not match, null for a value that is not text.
pub(crate) fn extract(value: &Value, pattern: &str, group: &str) -> Value {
    let Some(text) = value.as_str() else {
        return Value::Null;
    };
    let Ok(re) = compile(pattern) else {
        return Value::Null;
    };
    let hit = re
        .captures(text)
        .and_then(|c| c.name(group))
        .map_or("", |m| m.as_str());
    Value::String(hit.to_owned())
}
