//! The scan of a bulk a route node forwards to Java on its path index: no
//! item may name another index or an ingest pipeline, since either could
//! make Java auto-create an index the route node never asked about.
//!
//! Each action line is held whole, at most [`MAX_LINE`] bytes, and checked
//! before any of its bytes go on; a source line streams through unheld.
//! Lines are split as Java splits them, on `\n`. A refused line is never
//! sent, and the relay drops the upstream connection, so Java never holds
//! the whole body and runs none of it.
//!
//! The check is stricter than Java's parser, never looser: an action line
//! must be strict JSON (no comments, no repeated keys) holding exactly one
//! action, whose parameters name no `_index` but the path's and no
//! `pipeline`. A line of only whitespace is skipped, as Java skips it.

use std::fmt;

use serde::de::{self, DeserializeSeed, IgnoredAny, MapAccess, Visitor};

use crate::plugin_proxy::relay::Gate;

/// The parameters Java's bulk parser reads from an action line; it refuses
/// any other, and so does the scan, so a parameter a later Java adds is
/// refused until it is known not to send an item elsewhere.
const PARAMS: [&str; 12] = [
    "_index",
    "_id",
    "routing",
    "op_type",
    "version",
    "version_type",
    "retry_on_conflict",
    "pipeline",
    "_source",
    "if_seq_no",
    "if_primary_term",
    "require_alias",
];

/// The longest action line held to be checked.
pub(crate) const MAX_LINE: usize = 64 << 10;

/// The scan of one bulk's body.
pub(crate) struct BulkScan {
    /// The path's index: the only one an item may name.
    index: String,
    /// The action line read so far.
    line: Vec<u8>,
    /// Whether the next line is a source line, streamed unheld.
    source: bool,
    /// Why the body was refused.
    refused: Option<String>,
}

impl BulkScan {
    /// The scan of a bulk on path index `index`.
    pub(crate) fn new(index: &str) -> Self {
        Self {
            // ALLOC: one name, the request line's.
            index: index.to_owned(),
            // ALLOC: one action line, reserved by the forward.
            line: Vec::with_capacity(MAX_LINE),
            source: false,
            refused: None,
        }
    }

    /// Why the body was refused, once it was.
    pub(crate) fn refused(&self) -> Option<&str> {
        self.refused.as_deref()
    }

    fn refuse(&mut self, why: String) -> String {
        self.refused = Some(why.clone());
        why
    }

    /// Checks the held action line and gives it out.
    fn release(&mut self, out: &mut Vec<u8>, newline: bool) -> Result<(), String> {
        match check(&self.line, &self.index) {
            Ok(source) => {
                out.extend_from_slice(&self.line);
                if newline {
                    out.push(b'\n');
                }
                self.line.clear();
                self.source = source;
                Ok(())
            }
            Err(why) => Err(self.refuse(why)),
        }
    }
}

impl Gate for BulkScan {
    fn pass(&mut self, mut chunk: &[u8], out: &mut Vec<u8>) -> Result<(), String> {
        if let Some(why) = &self.refused {
            return Err(why.clone());
        }
        while !chunk.is_empty() {
            let end = chunk.iter().position(|b| *b == b'\n');
            let (part, rest) = match end {
                Some(at) => (&chunk[..at], &chunk[at.saturating_add(1)..]),
                None => (chunk, &[][..]),
            };
            if self.source {
                // ALLOC: within the forward's reservation: what `out` holds
                // is at most one body chunk and one action line.
                out.extend_from_slice(part);
                if end.is_some() {
                    out.push(b'\n');
                    self.source = false;
                }
            } else {
                if self.line.len().saturating_add(part.len()) > MAX_LINE {
                    // ALLOC: error path; one message.
                    return Err(self.refuse(format!(
                        "a bulk action line forwarded to the stock cluster is longer than [{MAX_LINE}] bytes"
                    )));
                }
                // ALLOC: one action line, at most MAX_LINE bytes, within the
                // forward's reservation.
                self.line.extend_from_slice(part);
                if end.is_some() {
                    self.release(out, true)?;
                }
            }
            chunk = rest;
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut Vec<u8>) -> Result<(), String> {
        if let Some(why) = &self.refused {
            return Err(why.clone());
        }
        if self.line.is_empty() {
            return Ok(());
        }
        self.release(out, false)
    }
}

/// Checks one action line: whether a source line follows it.
fn check(line: &[u8], index: &str) -> Result<bool, String> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if line.iter().all(|b| matches!(b, b' ' | b'\t' | b'\r')) {
        return Ok(false);
    }
    let mut de = serde_json::Deserializer::from_slice(line);
    let action = de::Deserializer::deserialize_map(&mut de, Line { index })
        .and_then(|action| de.end().map(|()| action))
        .map_err(|e| {
            // ALLOC: error path; one message.
            format!("a bulk action line forwarded to the stock cluster is refused: {e}")
        })?;
    Ok(action != "delete")
}

/// One action line: `{"<action>": {<parameters>}}`.
struct Line<'i> {
    index: &'i str,
}

impl<'de> Visitor<'de> for Line<'_> {
    type Value = &'static str;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object holding one bulk action")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let Some(name) = map.next_key::<std::borrow::Cow<'de, str>>()? else {
            return Err(de::Error::custom("the line names no action"));
        };
        let action = ["create", "delete", "index", "update"]
            .into_iter()
            .find(|a| *a == name)
            .ok_or_else(|| de::Error::custom(format!("[{name}] is not a bulk action")))?;
        map.next_value_seed(Params { index: self.index })?;
        if map.next_key::<IgnoredAny>()?.is_some() {
            return Err(de::Error::custom("the line names more than one action"));
        }
        Ok(action)
    }
}

/// An action's parameters.
struct Params<'i> {
    index: &'i str,
}

impl<'de> DeserializeSeed<'de> for Params<'_> {
    type Value = ();

    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for Params<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object of bulk action parameters")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        // Which of PARAMS were seen: a repeated one is refused.
        let mut seen = [false; PARAMS.len()];
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            let Some(at) = PARAMS.iter().position(|p| *p == key) else {
                return Err(de::Error::custom(format!(
                    "[{key}] is not a bulk action parameter"
                )));
            };
            if std::mem::replace(&mut seen[at], true) {
                return Err(de::Error::custom(format!("[{key}] is repeated")));
            }
            match key.as_ref() {
                "_index" => {
                    let named = map.next_value::<std::borrow::Cow<'de, str>>()?;
                    if named != self.index {
                        return Err(de::Error::custom(format!(
                            "an item names index [{named}]: a bulk sent to the stock cluster on [{}] names no other index",
                            self.index
                        )));
                    }
                }
                "pipeline" => {
                    return Err(de::Error::custom(
                        "an item names an ingest pipeline, which could send it to another index",
                    ));
                }
                _ => {
                    map.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "bulk_scan_tests.rs"]
mod tests;
