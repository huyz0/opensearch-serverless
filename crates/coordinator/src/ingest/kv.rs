//! The `kv` processor, as `ingest-common`'s `KeyValueProcessor` runs it
//! ([ingest-kv](../../../../docs/specs/ingest-kv/SPEC.md)).

use std::collections::HashSet;

use oss_doc::mapping::json::Json;
use regex::Regex;

use super::compile::{allow, flag, plain, required, text};
use super::run::{find, find_mut, kind, put};

/// The longest `field_split`, `value_split`, `prefix` and trim set a stored
/// definition may carry: each is applied to every document.
const TEXT_BYTES: usize = 4 << 10;
/// The most a compiled split pattern may take.
const REGEX_BYTES: usize = 256 << 10;
/// The most keys an `include_keys` or `exclude_keys` list may name.
const KEYS: usize = 4_096;

/// A compiled `kv`.
#[derive(Debug, Clone)]
pub(crate) struct Kv {
    field: String,
    field_split: Regex,
    value_split: Regex,
    /// The `value_split` as written, for the error that names it.
    value_split_text: String,
    include: Option<HashSet<String>>,
    exclude: Option<HashSet<String>>,
    target: Option<String>,
    ignore_missing: bool,
    trim_key: Option<Vec<char>>,
    trim_value: Option<Vec<char>>,
    strip_brackets: bool,
    prefix: Option<String>,
}

pub(super) fn compile(name: &str, config: &Json) -> Result<Kv, String> {
    allow(
        name,
        config,
        &[
            "field",
            "field_split",
            "value_split",
            "target_field",
            "include_keys",
            "exclude_keys",
            "ignore_missing",
            "trim_key",
            "trim_value",
            "strip_brackets",
            "prefix",
        ],
    )?;
    plain(name, config)?;
    let field_split = required(name, config, "field_split")?;
    let value_split = required(name, config, "value_split")?;
    Ok(Kv {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        field: required(name, config, "field")?.to_owned(),
        field_split: splitter("field_split", field_split)?,
        value_split: splitter("value_split", value_split)?,
        // ALLOC: compiled once a pipeline a bulk; bounded by TEXT_BYTES.
        value_split_text: value_split.to_owned(),
        include: keys(config, "include_keys")?,
        exclude: keys(config, "exclude_keys")?,
        target: text(config, "target_field")
            .filter(|t| !t.is_empty())
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            .map(str::to_owned),
        ignore_missing: flag(config, "ignore_missing", false)?,
        trim_key: trim_set(config, "trim_key")?,
        trim_value: trim_set(config, "trim_value")?,
        strip_brackets: flag(config, "strip_brackets", false)?,
        prefix: match config.get("prefix") {
            None | Some(Json::Null) => None,
            Some(Json::Str(p)) if p.len() <= TEXT_BYTES => Some(p.clone()), // ALLOC: one prefix.
            // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
            Some(_) => {
                return Err(format!(
                    "[prefix] must be a string of at most {TEXT_BYTES} bytes"
                ));
            }
        },
    })
}

/// A split pattern: Java's `Pattern` over the `regex` crate, refusing what the
/// two read differently and a pattern that matches nothing (Java's zero-width
/// rules for `split` are not ported).
fn splitter(key: &str, pattern: &str) -> Result<Regex, String> {
    if pattern.len() > TEXT_BYTES {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!("[{key}] is over {TEXT_BYTES} bytes"));
    }
    let flagged = pattern
        .match_indices("(?")
        .any(|(i, _)| !pattern[i..].starts_with("(?:"));
    if flagged || pattern.contains("\\v") || pattern.contains("\\b") || pattern.contains("\\B") {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!(
            "[{key}] is not a pattern this node runs: inline flags, named groups, \\v and word boundaries differ from Java's"
        ));
    }
    let regex = regex::RegexBuilder::new(pattern)
        .size_limit(REGEX_BYTES)
        .build()
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        .map_err(|e| format!("[{key}] is not a pattern this node runs: {e}"))?;
    if regex.is_match("") {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!("[{key}] must not match the empty string"));
    }
    Ok(regex)
}

fn keys(config: &Json, key: &str) -> Result<Option<HashSet<String>>, String> {
    match config.get(key) {
        None | Some(Json::Null) => Ok(None),
        Some(Json::Arr(items)) if items.len() <= KEYS => items
            .iter()
            .map(|i| match i {
                Json::Str(s) => Ok(s.clone()), // ALLOC: one key a list entry.
                // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
                _ => Err(format!("[{key}] must be a list of strings")),
            })
            .collect::<Result<_, _>>()
            .map(Some),
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        Some(_) => Err(format!("[{key}] must be a list of at most {KEYS} strings")),
    }
}

/// The characters a `trim_key` or `trim_value` names. Java pastes the text
/// into a `[...]` class; only plain characters are served, so no class syntax
/// or line terminator is read differently.
fn trim_set(config: &Json, key: &str) -> Result<Option<Vec<char>>, String> {
    let text = match config.get(key) {
        None | Some(Json::Null) => return Ok(None),
        Some(Json::Str(s)) if !s.is_empty() && s.len() <= TEXT_BYTES => s,
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        Some(_) => {
            return Err(format!(
                "[{key}] must be a non-empty string of at most {TEXT_BYTES} bytes"
            ));
        }
    };
    if text
        .chars()
        .any(|c| c.is_control() || "\\[]^-&~\u{2028}\u{2029}".contains(c))
    {
        // ALLOC: compiled once a pipeline a bulk; bounded by the definition (at most 1 MiB).
        return Err(format!(
            "[{key}] is not a character set this node runs: character class syntax and line terminators are refused"
        ));
    }
    // ALLOC: compiled once a pipeline a bulk; bounded by TEXT_BYTES.
    Ok(Some(text.chars().collect()))
}

/// `Pattern.split(input, limit)` for a pattern that never matches empty:
/// `limit` 2 cuts at the first match; 0 cuts at every one and drops trailing
/// empty pieces (a string with no match is one piece, kept even when empty).
fn split<'a>(pattern: &Regex, input: &'a str, two: bool) -> Vec<&'a str> {
    // ALLOC: one piece a separator in one field, at most its length.
    let mut parts = Vec::new();
    let mut at = 0;
    for m in pattern.find_iter(input) {
        parts.push(&input[at..m.start()]);
        at = m.end();
        if two {
            break;
        }
    }
    if at == 0 {
        return vec![input]; // ALLOC: one piece.
    }
    parts.push(&input[at..]);
    if !two {
        while parts.last().is_some_and(|p| p.is_empty()) {
            parts.pop();
        }
    }
    parts
}

/// The text before the final line terminator Java's `$` stops at, and that
/// terminator.
fn tail(s: &str) -> (&str, &str) {
    for t in ["\r\n", "\n", "\r", "\u{85}", "\u{2028}", "\u{2029}"] {
        if let Some(core) = s.strip_suffix(t) {
            return (core, t);
        }
    }
    (s, "")
}

/// `replaceAll("(^([set]+))|([set]+$)", "")`.
fn trim(s: &str, set: &[char]) -> String {
    let rest = s.trim_start_matches(|c| set.contains(&c));
    let (core, end) = tail(rest);
    // ALLOC: one trimmed key or value, at most its length.
    let mut out = core.trim_end_matches(|c| set.contains(&c)).to_owned();
    out.push_str(end);
    out
}

/// `replaceAll("(^[\\(\\[<\"'])|([\\]\\)>\"']$)", "")`.
fn strip_brackets(s: &str) -> String {
    let (core, end) = tail(s);
    let core = core
        .strip_prefix(['(', '[', '<', '"', '\''])
        .unwrap_or(core);
    let stripped = core
        .strip_suffix([']', ')', '>', '"', '\''])
        .unwrap_or(core);
    // ALLOC: one stripped value, at most its length.
    let mut out = stripped.to_owned();
    out.push_str(end);
    out
}

pub(super) fn run(kv: &Kv, doc: &mut Json) -> Result<(), String> {
    let path = &kv.field;
    let value = match find(doc, path) {
        None if kv.ignore_missing => return Ok(()),
        // ALLOC: one message.
        None => return Err(format!("field [{path}] doesn't exist")),
        Some(Json::Null) if kv.ignore_missing => return Ok(()),
        Some(Json::Null) => {
            // ALLOC: one message.
            return Err(format!(
                "field [{path}] is null, cannot extract key-value pairs. "
            ));
        }
        Some(Json::Str(s)) => s.clone(), // ALLOC: one copy of the field, at most the body limit.
        Some(other) => {
            // ALLOC: one message.
            return Err(format!(
                "field [{path}] of type [{}] cannot be cast to [java.lang.String]",
                kind(other)
            ));
        }
    };
    let base = match (&kv.target, &kv.prefix) {
        // ALLOC: one prefix path a document.
        (Some(t), p) => format!("{t}.{}", p.as_deref().unwrap_or_default()),
        (None, p) => p.clone().unwrap_or_default(),
    };
    for part in split(&kv.field_split, &value, false) {
        let [key, raw] = split(&kv.value_split, part, true)[..] else {
            // ALLOC: one message.
            return Err(format!(
                "field [{path}] does not contain value_split [{}]",
                kv.value_split_text
            ));
        };
        let key = kv
            .trim_key
            .as_deref()
            .map_or_else(|| key.to_owned(), |set| trim(key, set)); // ALLOC: one key.
        let allowed = kv.include.as_ref().is_none_or(|i| i.contains(&key))
            && kv.exclude.as_ref().is_none_or(|e| !e.contains(&key));
        if !allowed {
            continue;
        }
        let stripped = if kv.strip_brackets {
            strip_brackets(raw)
        } else {
            raw.to_owned() // ALLOC: one value.
        };
        let value = kv
            .trim_value
            .as_deref()
            .map_or(stripped.clone(), |set| trim(&stripped, set));
        append(doc, &format!("{base}{key}"), value)?; // ALLOC: one path a pair.
    }
    Ok(())
}

/// `IngestDocument.appendFieldValue` when the field is there, `setFieldValue`
/// when it is not.
fn append(doc: &mut Json, path: &str, value: String) -> Result<(), String> {
    match find_mut(doc, path) {
        Some(Json::Arr(items)) => {
            items.push(Json::Str(value));
            Ok(())
        }
        Some(slot) => {
            let old = std::mem::replace(slot, Json::Null);
            // ALLOC: the list that replaces a scalar.
            *slot = Json::Arr(vec![old, Json::Str(value)]);
            Ok(())
        }
        None => put(doc, path, Json::Str(value)),
    }
}
