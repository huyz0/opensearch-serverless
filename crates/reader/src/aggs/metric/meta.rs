//! An aggregation's `meta`: the object `AggregationBuilder.setMetadata` keeps
//! (read as `XContentParser.map()` reads it, into `HashMap`s) and
//! `InternalAggregation.doXContent` writes back first in the body, at
//! OpenSearch 3.10.0.
//!
//! The object is rendered once, when it is parsed: an object's keys in the
//! order a `HashMap` lists them, an integer as written, any other number as
//! `Double.toString` prints it.

use std::cell::RefCell;
use std::io::Write;

use oss_rest::write_json_str;

use crate::aggs::metric::double::write_java_double;
use crate::aggs::metric::hash_order::hash_map_order;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};

thread_local! {
    /// The `meta` of the aggregations the write open on this thread lists.
    // ALLOC: empty; a scope fills it with the request's `meta`.
    static METAS: RefCell<Vec<(String, String)>> = const { RefCell::new(Vec::new()) };
}

/// Runs `write` with `metas` (`(name, JSON text)`) written first in the
/// bodies of the top-level aggregations they name, restoring what was there.
pub fn scoped<R>(metas: &[(String, String)], write: impl FnOnce() -> R) -> R {
    struct Restore(Vec<(String, String)>);
    impl Drop for Restore {
        fn drop(&mut self) {
            let before = std::mem::take(&mut self.0);
            METAS.with(|cell| *cell.borrow_mut() = before);
        }
    }
    // ALLOC: one entry a `meta`, bounded by the request's.
    let _restore = Restore(METAS.with(|cell| cell.replace(metas.to_vec())));
    write()
}

/// The `meta` text the open scope holds for the top-level aggregation `name`.
pub fn current(name: &str) -> Option<String> {
    METAS.with(|cell| {
        cell.borrow()
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, j)| j.clone())
    })
}

/// The deepest `meta` nests; deeper is refused rather than recursed into.
const MAX_DEPTH: usize = 32;

/// The text of the `meta` object whose start the parser has just read.
pub fn parse_meta(p: &mut Parser<'_>) -> Result<String, DslError> {
    // ALLOC: the rendered text of one `meta`, bounded by the body's recording.
    let mut out = Vec::new();
    write_object(p, &mut out, 0)?;
    String::from_utf8(out).map_err(|_| DslError::illegal("meta is not valid UTF-8".to_owned()))
}

/// One value, given its first token.
fn write_value(
    p: &mut Parser<'_>,
    kind: Kind,
    out: &mut Vec<u8>,
    depth: usize,
) -> Result<(), DslError> {
    if depth >= MAX_DEPTH {
        return Err(DslError::unsupported("a [meta] nested more than 32 levels"));
    }
    match kind {
        Kind::StartObject => write_object(p, out, depth),
        Kind::StartArray => {
            out.push(b'[');
            let mut first = true;
            loop {
                match p.next_token() {
                    Some(Kind::EndArray) | None => break,
                    Some(item) => {
                        if !first {
                            out.push(b',');
                        }
                        first = false;
                        write_value(p, item, out, depth.saturating_add(1))?;
                    }
                }
            }
            out.push(b']');
            Ok(())
        }
        Kind::String => write_json_str(out, p.text()).map_err(io_failure),
        Kind::Bool => {
            out.extend_from_slice(p.text().as_bytes());
            Ok(())
        }
        Kind::Null => {
            out.extend_from_slice(b"null");
            Ok(())
        }
        Kind::Number => {
            let text = p.text();
            if text.parse::<i128>().is_ok() {
                out.extend_from_slice(text.as_bytes());
            } else {
                let value: f64 = text
                    .parse()
                    // ALLOC: error path; one message.
                    .map_err(|_| DslError::illegal(format!("not a number: [{text}]")))?;
                write_java_double(out, value).map_err(io_failure)?;
            }
            Ok(())
        }
        Kind::FieldName | Kind::EndObject | Kind::EndArray => Err(DslError::illegal(
            // ALLOC: error path; one message.
            format!("unexpected token [{}] in meta", kind.name()),
        )),
    }
}

/// An object, the parser just past its start: keys in `HashMap` order, a
/// repeated key keeping its last value.
fn write_object(p: &mut Parser<'_>, out: &mut Vec<u8>, depth: usize) -> Result<(), DslError> {
    // ALLOC: one entry a key of the object, bounded by the body's recording.
    let mut entries: Vec<(String, Vec<u8>)> = Vec::new();
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => {
                // ALLOC: one key, bounded by the body's recording.
                let key = p.text().to_owned();
                let Some(kind) = p.next_token() else { break };
                // ALLOC: one rendered value, bounded by the body's recording.
                let mut value = Vec::new();
                write_value(p, kind, &mut value, depth.saturating_add(1))?;
                match entries.iter_mut().find(|(k, _)| *k == key) {
                    Some(slot) => slot.1 = value,
                    None => entries.push((key, value)),
                }
            }
            Some(other) => {
                return Err(DslError::illegal(
                    // ALLOC: error path; one message.
                    format!("unexpected token [{}] in meta", other.name()),
                ));
            }
        }
    }
    // ALLOC: one reference a key.
    let names: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
    out.push(b'{');
    for (i, at) in hash_map_order(&names).into_iter().enumerate() {
        let Some((key, value)) = entries.get(at) else {
            continue;
        };
        if i > 0 {
            out.push(b',');
        }
        write_json_str(out, key).map_err(io_failure)?;
        out.push(b':');
        out.extend_from_slice(value);
    }
    out.push(b'}');
    Ok(())
}

fn io_failure(e: std::io::Error) -> DslError {
    // ALLOC: error path; one message.
    DslError::illegal(format!("meta could not be written: {e}"))
}

/// Writes `"meta":<json>` into `out` (the first field of a body).
pub fn write_meta_field(out: &mut dyn Write, json: &str) -> std::io::Result<()> {
    out.write_all(b"\"meta\":")?;
    out.write_all(json.as_bytes())
}

/// Writes the body `write` produces for the aggregation `name`, `meta`
/// first when the open scope holds one for it.
///
/// # Errors
///
/// The writer's, or `write`'s.
pub fn write_with_meta(
    out: &mut dyn Write,
    name: &str,
    write: impl FnOnce(&mut dyn Write) -> std::io::Result<()>,
) -> std::io::Result<()> {
    let Some(meta) = current(name) else {
        return write(out);
    };
    // The body is written first so the comma after `meta` is only written
    // when there is something after it.
    // ALLOC: the rendered body of one aggregation with a `meta`.
    let mut body = Vec::new();
    write(&mut body)?;
    write_meta_field(out, &meta)?;
    if !body.is_empty() {
        out.write_all(b",")?;
        out.write_all(&body)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "meta_tests.rs"]
mod tests;
