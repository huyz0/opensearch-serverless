//! Field masking in a returned `_source`: each scalar under a masked path
//! becomes the hex of BLAKE2b-256 over the salt then the value's text.

use blake2::digest::consts::U32;
use blake2::{Blake2b, Digest};

use super::source_filter::SourceFilter;
use super::source_map::Value;

/// The hex digest of `value` under `salt`.
pub(super) fn digest(salt: &str, value: &str) -> String {
    let mut hash = Blake2b::<U32>::new();
    hash.update(salt.as_bytes());
    hash.update(value.as_bytes());
    // ALLOC: one digest, 64 characters.
    let mut out = String::with_capacity(64);
    for byte in hash.finalize() {
        for nibble in [byte >> 4, byte & 15] {
            out.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
        }
    }
    out
}

/// `value` with every scalar replaced by its digest.
fn mask_all<'a>(value: Value<'a>, salt: &str) -> Value<'a> {
    match value {
        Value::Object(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k, mask_all(v, salt)))
                // ALLOC: one entry a key of the masked object, bounded by the source.
                .collect(),
        ),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|v| mask_all(v, salt))
                // ALLOC: one value of the masked array, bounded by the source.
                .collect(),
        ),
        Value::Str(s) => Value::Masked(digest(salt, s)),
        Value::Num(text) => Value::Masked(digest(salt, text)),
        Value::Bool(b) => Value::Masked(digest(salt, if b { "true" } else { "false" })),
        other => other,
    }
}

/// Whether `path` is a masked name or under one.
fn under(path: &str, masked: &[String]) -> bool {
    masked.iter().any(|m| {
        path == m
            || path
                .strip_prefix(m.as_str())
                .is_some_and(|r| r.starts_with('.'))
    })
}

/// Whether some masked name lies below `path`.
fn above(path: &str, masked: &[String]) -> bool {
    masked
        .iter()
        .any(|m| m.strip_prefix(path).is_some_and(|r| r.starts_with('.')))
}

/// `entries` of the object at `prefix` with the masked fields replaced.
pub(super) fn mask_object<'a>(
    entries: Vec<(&'a str, Value<'a>)>,
    f: &SourceFilter,
    prefix: &str,
) -> Vec<(&'a str, Value<'a>)> {
    entries
        .into_iter()
        .map(|(key, value)| {
            // ALLOC: one path a key, at most the source's depth in key lengths.
            let path = if prefix.is_empty() {
                // ALLOC: as above.
                key.to_owned()
            } else {
                // ALLOC: as above.
                format!("{prefix}.{key}")
            };
            let value = if under(&path, &f.masked) {
                mask_all(value, &f.salt)
            } else if above(&path, &f.masked) {
                mask_value(value, f, &path)
            } else {
                value
            };
            (key, value)
        })
        // ALLOC: one entry a key, bounded by the stored source.
        .collect()
}

/// A value at `path` that holds masked names below it: objects and arrays
/// are descended (an array adds no path part), a scalar stays.
fn mask_value<'a>(value: Value<'a>, f: &SourceFilter, path: &str) -> Value<'a> {
    match value {
        Value::Object(entries) => Value::Object(mask_object(entries, f, path)),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|v| mask_value(v, f, path))
                // ALLOC: one value of the array, bounded by the stored source.
                .collect(),
        ),
        other => other,
    }
}

#[cfg(test)]
#[path = "source_mask_tests.rs"]
mod tests;
