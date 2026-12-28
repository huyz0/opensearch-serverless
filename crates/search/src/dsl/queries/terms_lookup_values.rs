//! A `terms` lookup's values read from the looked-up `_source`, as
//! OpenSearch reads them: its get filters the source to the path
//! (`XContentMapValues.filter` with the path as the one include), then
//! `XContentMapValues.extractRawValues` walks what is left.
//!
//! No filtered copy is built. The filter's include is the automaton of
//! `path` or `path.*`; a key's state is how much of the path the key and
//! its parents spell. An entry survives when its state accepts (the whole
//! value is kept, a null too), or when it is an object or array that keeps
//! something; a scalar elsewhere is dropped, as is an empty container.
//! The walk then follows only surviving entries, so a shorter dotted key
//! the filter drops no longer hides a longer one.

use oss_rest::json::{Limits, Tokenizer};

use super::MAX_LOOKUP_RECORDED_BYTES;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser, Recorder};
use crate::dsl::values::Value;

/// The include automaton of `path` or `path.*`: a state is the bytes of
/// the path matched, or past its end after a dot (every key accepted).
#[derive(Clone, Copy)]
struct Include<'p> {
    path: &'p [u8],
}

/// A live state of [`Include`].
type State = usize;

impl Include<'_> {
    /// The state past `path` and a dot, where every key is accepted.
    fn all(self) -> State {
        self.path.len().saturating_add(1)
    }

    fn accepts(self, s: State) -> bool {
        s >= self.path.len()
    }

    fn step(self, s: State, c: u8) -> Option<State> {
        if s == self.all() {
            return Some(s);
        }
        if s == self.path.len() {
            return (c == b'.').then(|| self.all());
        }
        (self.path.get(s) == Some(&c)).then(|| s.saturating_add(1))
    }

    fn key(self, s: State, key: &str) -> Option<State> {
        key.bytes().try_fold(s, |s, c| self.step(s, c))
    }

    /// Whether the entry under the cursor, its key at `s`, survives.
    fn survives(self, p: &Parser<'_>, s: State) -> bool {
        if self.accepts(s) {
            return true;
        }
        match p.current_token() {
            Some(Kind::StartObject) => self
                .step(s, b'.')
                .is_some_and(|s| self.object_keeps(&mut p.clone(), s)),
            Some(Kind::StartArray) => self.array_keeps(&mut p.clone(), s),
            _ => false,
        }
    }

    /// Whether the object under the cursor, its keys from `s`, keeps an
    /// entry; the cursor ends on its end.
    fn object_keeps(self, p: &mut Parser<'_>, s: State) -> bool {
        let mut keeps = false;
        loop {
            match p.next_token() {
                Some(Kind::EndObject) | None => return keeps,
                Some(Kind::FieldName) => {}
                Some(_) => continue,
            }
            let at = self.key(s, p.text());
            p.next_token();
            keeps = keeps || at.is_some_and(|t| self.survives(p, t));
            p.skip_children();
        }
    }

    /// Whether the array under the cursor, at `s`, keeps an element; the
    /// cursor ends on its end. Only containers can: the state does not
    /// accept, or the array would have been kept whole.
    fn array_keeps(self, p: &mut Parser<'_>, s: State) -> bool {
        let mut keeps = false;
        loop {
            match p.next_token() {
                Some(Kind::EndArray) | None => return keeps,
                Some(Kind::StartObject) => {
                    keeps = keeps
                        || self
                            .step(s, b'.')
                            .is_some_and(|s| self.object_keeps(&mut p.clone(), s));
                    p.skip_children();
                }
                Some(Kind::StartArray) => {
                    keeps = keeps || self.array_keeps(&mut p.clone(), s);
                    p.skip_children();
                }
                Some(_) => keeps = keeps || self.accepts(s),
            }
        }
    }
}

/// `extractRawValues(path, filter(source))`: recorded into `rec`, then
/// walked.
pub(super) fn values_at(
    source: &[u8],
    path: &str,
    mut rec: Recorder,
) -> Result<Vec<Value>, DslError> {
    let first = source.iter().find(|b| !b.is_ascii_whitespace());
    if first != Some(&b'{') {
        return Err(DslError::unsupported(
            "a [terms] lookup of a document whose source is not JSON",
        ));
    }
    let mut tokenizer = Tokenizer::new(Limits {
        string_chunk: 4096,
        ..Limits::default()
    });
    let recorded = tokenizer
        .feed(source, &mut rec)
        .and_then(|()| tokenizer.finish(&mut rec));
    if let Err(DslError::TooLarge { .. }) = recorded {
        // ALLOC: error path; one message.
        return Err(DslError::unsupported(&format!(
            "a [terms] lookup of a document over [{MAX_LOOKUP_RECORDED_BYTES}] recorded bytes"
        )));
    }
    recorded?;
    let walk = Walk {
        pieces: elements(path),
        include: Include {
            path: path.as_bytes(),
        },
    };
    // ALLOC: one entry a value found, bounded by the source's recording.
    let mut out = Vec::new();
    let mut p = rec.parser();
    if p.next_token() == Some(Kind::StartObject) {
        walk.object(&mut p, 0, 0, &mut out);
    }
    Ok(out)
}

/// `path.split("\\.")`: Java's split, which keeps a lone empty text and
/// drops trailing empty pieces.
pub(super) fn elements(path: &str) -> Vec<&str> {
    if path.is_empty() {
        // ALLOC: one piece.
        return vec![""];
    }
    // ALLOC: one piece a dot of the path, bounded by the body's recording.
    let mut pieces: Vec<&str> = path.split('.').collect();
    while pieces.last() == Some(&"") {
        pieces.pop();
    }
    pieces
}

/// Where `key` takes the path to: `Some(j)` when it is `path[at..j]`
/// joined by dots.
fn reach(key: &str, path: &[&str], at: usize) -> Option<usize> {
    let mut rest = key;
    for (j, piece) in path.iter().enumerate().skip(at) {
        rest = rest.strip_prefix(piece)?;
        if rest.is_empty() {
            return Some(j.saturating_add(1));
        }
        rest = rest.strip_prefix('.')?;
    }
    None
}

/// The walk of `extractRawValues` over what the filter keeps.
struct Walk<'p> {
    pieces: Vec<&'p str>,
    include: Include<'p>,
}

impl Walk<'_> {
    /// `extractRawValues(values, map, path, at)`: on an object's start, its
    /// keys from filter state `s`, ends on its end. The value followed is
    /// the one under the shortest run of path pieces naming a key that
    /// survives the filter and is not null, the last of a repeated key
    /// winning as a map's put does.
    fn object(&self, p: &mut Parser<'_>, at: usize, s: State, out: &mut Vec<Value>) {
        // ALLOC: at most one entry a piece of the path.
        let mut found: Vec<(usize, Option<(Parser<'_>, State)>)> = Vec::new();
        loop {
            match p.next_token() {
                Some(Kind::EndObject) | None => break,
                Some(Kind::FieldName) => {}
                Some(_) => continue,
            }
            let key = p.text();
            let reached = reach(key, &self.pieces, at);
            let state = self.include.key(s, key);
            p.next_token();
            if let Some(j) = reached {
                let kept = state.filter(|&t| {
                    p.current_token() != Some(Kind::Null) && self.include.survives(p, t)
                });
                let value = kept.map(|t| (p.clone(), t));
                match found.iter_mut().find(|(k, _)| *k == j) {
                    Some(slot) => slot.1 = value,
                    None => found.push((j, value)),
                }
            }
            p.skip_children();
        }
        let best = found
            .into_iter()
            .filter_map(|(j, v)| v.map(|v| (j, v)))
            .min_by_key(|(j, _)| *j);
        if let Some((j, (mut v, t))) = best {
            self.value(&mut v, j, t, out);
        }
    }

    /// `extractRawValues(values, list, path, at)` over an array the filter
    /// kept at state `s`: on its start, ends on its end; nulls are skipped.
    fn array(&self, p: &mut Parser<'_>, at: usize, s: State, out: &mut Vec<Value>) {
        loop {
            match p.next_token() {
                Some(Kind::EndArray) | None => break,
                Some(Kind::Null) => {}
                Some(Kind::StartObject) => match self.include.step(s, b'.') {
                    Some(inner) => self.object(p, at, inner, out),
                    None => p.skip_children(),
                },
                Some(Kind::StartArray) => self.array(p, at, s, out),
                Some(kind) if self.include.accepts(s) => self.scalar(p, kind, at, out),
                Some(_) => {}
            }
        }
    }

    /// The kept value under the cursor, `at` pieces of the path in, its
    /// key at filter state `s`.
    fn value(&self, p: &mut Parser<'_>, at: usize, s: State, out: &mut Vec<Value>) {
        match p.current_token() {
            Some(Kind::StartObject) => {
                if let Some(inner) = self.include.step(s, b'.') {
                    self.object(p, at, inner, out);
                }
            }
            Some(Kind::StartArray) => self.array(p, at, s, out),
            Some(kind) => self.scalar(p, kind, at, out),
            None => {}
        }
    }

    /// A scalar counts only at the path's end.
    fn scalar(&self, p: &Parser<'_>, kind: Kind, at: usize, out: &mut Vec<Value>) {
        if at != self.pieces.len() {
            return;
        }
        // ALLOC: one value, bounded by the source's recording.
        let text = || p.text().to_owned();
        match kind {
            Kind::String => out.push(Value::Str(text())),
            Kind::Number => out.push(Value::Number(text())),
            Kind::Bool => out.push(Value::Bool(p.text() == "true")),
            _ => {}
        }
    }
}
