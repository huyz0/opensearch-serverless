//! Field masking in a returned `_source`: each scalar under a masked path
//! is replaced by a digest of the salt then the value's text, or by a regex
//! rewrite of its text. The entry grammar is `oss_types::mask`.

use std::sync::{Arc, OnceLock};

use blake2::digest::consts::U32;
use blake2::{Blake2b, Digest};
use oss_types::mask::{self, Action, Algorithm};
use regex::{Regex, RegexBuilder};

use super::source_filter::SourceFilter;
use super::source_map::Value;

/// What one compiled rule does to a scalar's text.
enum Rewrite {
    Digest(Algorithm),
    Regex { re: Regex, replacement: String },
}

/// One masked-field entry, compiled.
struct Rule {
    field: String,
    rewrite: Rewrite,
}

/// The entries of a [`SourceFilter`], compiled once for the filter and shared
/// by every clone (every hit and shard of one request). Equal by its entries.
#[derive(Clone, Default)]
pub struct Rules(Arc<OnceLock<Vec<Rule>>>);

impl std::fmt::Debug for Rules {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Rules")
    }
}

impl PartialEq for Rules {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

fn compile(entries: &[String]) -> Vec<Rule> {
    entries
        .iter()
        .map(|entry| {
            // ALLOC: one field name an entry, at most the entries of one request.
            let field = mask::field_of(entry).to_owned();
            // An entry that does not parse or compile masks by the default
            // digest: a bad entry never shows the value.
            let rewrite = match mask::parse(entry).map(|e| e.action) {
                Some(Action::Digest(a)) => Rewrite::Digest(a),
                Some(Action::Regex {
                    pattern,
                    replacement,
                }) => RegexBuilder::new(pattern)
                    .size_limit(mask::REGEX_SIZE_LIMIT)
                    .build()
                    .map_or(Rewrite::Digest(Algorithm::Blake2b), |re| Rewrite::Regex {
                        re,
                        // ALLOC: one replacement an entry, at most 256 bytes.
                        replacement: replacement.to_owned(),
                    }),
                None => Rewrite::Digest(Algorithm::Blake2b),
            };
            Rule { field, rewrite }
        })
        // ALLOC: one rule an entry of the request's role, at most the stored entries.
        .collect()
}

impl Rules {
    fn of<'a>(&'a self, f: &SourceFilter) -> &'a [Rule] {
        self.0.get_or_init(|| compile(&f.masked))
    }
}

fn hex(bytes: &[u8]) -> String {
    // ALLOC: one digest, at most 128 characters.
    let mut out = String::with_capacity(bytes.len().saturating_mul(2));
    for byte in bytes {
        for nibble in [byte >> 4, byte & 15] {
            out.push(char::from_digit(u32::from(nibble), 16).unwrap_or('0'));
        }
    }
    out
}

/// The hex digest of `value` under `salt`, by BLAKE2b-256.
#[cfg(test)]
pub(super) fn digest(salt: &str, value: &str) -> String {
    digest_with(Algorithm::Blake2b, salt, value)
}

fn digest_with(algorithm: Algorithm, salt: &str, value: &str) -> String {
    use sha2::{Sha224, Sha256, Sha384, Sha512};
    fn run<D: sha2::Digest>(salt: &str, value: &str) -> String {
        let mut h = D::new();
        h.update(salt.as_bytes());
        h.update(value.as_bytes());
        hex(&h.finalize())
    }
    match algorithm {
        Algorithm::Blake2b => {
            let mut hash = Blake2b::<U32>::new();
            hash.update(salt.as_bytes());
            hash.update(value.as_bytes());
            hex(&hash.finalize())
        }
        Algorithm::Sha224 => run::<Sha224>(salt, value),
        Algorithm::Sha256 => run::<Sha256>(salt, value),
        Algorithm::Sha384 => run::<Sha384>(salt, value),
        Algorithm::Sha512 => run::<Sha512>(salt, value),
    }
}

/// `text` rewritten by each rule in turn.
fn rewrite(rules: &[&Rule], salt: &str, text: &str) -> String {
    // ALLOC: one value's text, at most its length times a replacement's growth.
    let mut out = text.to_owned();
    for rule in rules {
        out = match &rule.rewrite {
            Rewrite::Digest(a) => digest_with(*a, salt, &out),
            Rewrite::Regex { re, replacement } => {
                re.replace_all(&out, replacement.as_str()).into_owned()
            }
        };
    }
    out
}

/// Whether `pattern` (`*` any run, `?` one character) matches all of `text`.
// ARITH: indices into the two slices, each stepped by one and bounded by their lengths.
#[allow(clippy::arithmetic_side_effects)]
fn glob(pattern: &[u8], text: &[u8]) -> bool {
    let (mut p, mut t) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p += 1;
            }
            Some(&c) if c == b'?' || c == text[t] => {
                p += 1;
                t += 1;
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp + 1;
                    t = st + 1;
                    star = Some((sp, st + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

/// The rules that apply to `path`, in entry order: those whose field covers
/// the path or a parent of it, up to and including the first digest. A regex
/// that finds nothing therefore never exposes a value a later digest masks.
fn covering<'r>(path: &str, rules: &'r [Rule]) -> Vec<&'r Rule> {
    // ALLOC: the rules of one path, at most the entries of one permission.
    let mut found = Vec::new();
    for r in rules {
        let hit = glob(r.field.as_bytes(), path.as_bytes())
            || path.match_indices('.').any(|(i, _)| {
                path.get(..i)
                    .is_some_and(|parent| glob(r.field.as_bytes(), parent.as_bytes()))
            });
        if hit {
            found.push(r);
            if matches!(r.rewrite, Rewrite::Digest(_)) {
                break;
            }
        }
    }
    found
}

/// `value` with every scalar rewritten by `rule`.
fn mask_all<'a>(value: Value<'a>, rule: &[&Rule], salt: &str) -> Value<'a> {
    match value {
        Value::Object(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(k, v)| (k, mask_all(v, rule, salt)))
                // ALLOC: one entry a key of the masked object, bounded by the source.
                .collect(),
        ),
        Value::Array(values) => Value::Array(
            values
                .into_iter()
                .map(|v| mask_all(v, rule, salt))
                // ALLOC: one value of the masked array, bounded by the source.
                .collect(),
        ),
        Value::Str(s) => Value::Masked(rewrite(rule, salt, s)),
        Value::Num(text) => Value::Masked(rewrite(rule, salt, text)),
        Value::Bool(b) => Value::Masked(rewrite(rule, salt, if b { "true" } else { "false" })),
        other => other,
    }
}

/// Whether some rule's field could cover a path below `path`: a plain field
/// that starts with it, or any wildcard field (checked when descended to).
fn above(path: &str, rules: &[Rule]) -> bool {
    rules.iter().any(|r| {
        r.field.contains(['*', '?'])
            || r.field
                .strip_prefix(path)
                .is_some_and(|rest| rest.starts_with('.'))
    })
}

/// `entries` of the object at `prefix` with the masked fields replaced.
pub(super) fn mask_object<'a>(
    entries: Vec<(&'a str, Value<'a>)>,
    f: &SourceFilter,
    prefix: &str,
) -> Vec<(&'a str, Value<'a>)> {
    let rules = f.rules.of(f);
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
            let cover = covering(&path, rules);
            let value = if !cover.is_empty() {
                mask_all(value, &cover, &f.salt)
            } else if above(&path, rules) {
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
