//! `filter_path`: keeps only the parts of a JSON answer a caller names.
//!
//! Follows `FilterPath` and `FilterPathBasedFilter`
//! (libs/core/src/main/java/org/opensearch/core/xcontent/filtering/) at
//! huyz0/OpenSearch@49f238ed: a comma-separated list of dotted paths, each
//! segment a name or a glob with `*`, and `**` for any number of levels;
//! arrays are looked through, an object or array left with nothing in it is
//! dropped, and an answer with nothing left is `{}`. The answer streams
//! through the filter token by token, so it is never held whole: the state
//! is one frame a nesting level and the paths still alive at it. Errors are
//! not filtered, as stock builds them without the filter.

use std::io::Write;

use crate::error::RestError;
use crate::json::{JsonError, Limits, Token, TokenSink, Tokenizer};
use crate::json_out::write_str;

/// The most paths one `filter_path` holds.
const MAX_PATHS: usize = 64;

/// The most segments one path holds.
const MAX_SEGMENTS: usize = 32;

/// One segment of a path.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Seg {
    /// A name, with `*` matching any run of characters.
    Glob(String),
    /// `**`: any number of levels, none included.
    Any,
}

/// Where one path has got to: its index and the segment the next key meets.
type Cursor = (u16, u16);

/// The paths alive for a value, and whether some path ended on it.
#[derive(Clone, Debug, Default)]
struct Match {
    cursors: Vec<Cursor>,
    full: bool,
}

/// One open object or array the answer has not finished.
#[derive(Debug)]
struct Frame {
    object: bool,
    /// Whether its opening bracket has been written.
    opened: bool,
    /// The members or elements written so far.
    written: usize,
    /// The paths its members' keys (or its elements) meet.
    cursors: Vec<Cursor>,
    /// Its key in the parent object, when there is one.
    key: Option<String>,
}

/// What the filter does with the tokens of the value now streaming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Deciding token by token.
    Choose,
    /// Inside a value a path ended on: everything is written.
    Pass,
    /// Inside a value no path reaches: nothing is written; the depth counts
    /// its open brackets.
    Skip(usize),
}

/// The decisions, fed by the tokenizer.
#[derive(Debug)]
struct Sink {
    paths: Vec<Vec<Seg>>,
    stack: Vec<Frame>,
    next: Match,
    key: Option<String>,
    mode: Mode,
    /// The containers open inside a passed value: whether each is an array,
    /// and whether it has had a member yet.
    passing: Vec<(bool, bool)>,
    /// Whether a string value is part way through.
    in_string: bool,
    /// Whether the root is an object, once it has started.
    root_object: Option<bool>,
    /// Whether the root's opening bracket has been written.
    root_written: bool,
    out: Vec<u8>,
}

/// A `filter_path` and its streaming state, for one answer.
#[derive(Debug)]
pub(crate) struct Filter {
    tokens: Tokenizer,
    sink: Sink,
}

/// Why `filter_path` cannot be applied.
fn refuse(reason: &str) -> RestError {
    RestError::illegal_argument(reason)
}

impl Filter {
    /// The filter `spec` names; nothing when it names no path.
    ///
    /// # Errors
    ///
    /// 400 for an exclusion (`-`), which this does not support, or a list
    /// past its bounds.
    pub(crate) fn parse(spec: &str) -> Result<Option<Self>, RestError> {
        // ALLOC: the paths, bounded by MAX_PATHS and MAX_SEGMENTS.
        let mut paths = Vec::new();
        for path in spec.split(',').map(str::trim).filter(|p| !p.is_empty()) {
            if path.starts_with('-') {
                return Err(refuse(
                    "filter_path does not support exclusions (a path starting with '-')",
                ));
            }
            let segs: Vec<Seg> = path
                .split('.')
                .map(|s| match s {
                    "**" => Seg::Any,
                    // ALLOC: one segment.
                    s => Seg::Glob(s.to_owned()),
                })
                .collect();
            if segs.len() > MAX_SEGMENTS {
                return Err(refuse("filter_path has a path of more than 32 segments"));
            }
            paths.push(segs);
        }
        if paths.len() > MAX_PATHS {
            return Err(refuse("filter_path names more than 64 paths"));
        }
        if paths.is_empty() {
            return Ok(None);
        }
        let start = (0..paths.len())
            .map(|p| (u16::try_from(p).unwrap_or(u16::MAX), 0))
            // ALLOC: one cursor a path.
            .collect();
        let limits = Limits {
            max_key_bytes: 1 << 16,
            string_chunk: 8 << 10,
            ..Limits::default()
        };
        Ok(Some(Self {
            tokens: Tokenizer::new(limits),
            sink: Sink {
                paths,
                // ALLOC: one frame a nesting level, bounded by the tokenizer's depth.
                stack: Vec::new(),
                next: Match {
                    cursors: start,
                    full: false,
                },
                key: None,
                mode: Mode::Choose,
                // ALLOC: one entry a nesting level inside a passed value.
                passing: Vec::new(),
                in_string: false,
                root_object: None,
                root_written: false,
                // ALLOC: the filtered bytes of one chunk.
                out: Vec::new(),
            },
        }))
    }

    /// Filters `chunk`, writing what is kept to `out`.
    pub(crate) fn feed(&mut self, chunk: &[u8], out: &mut dyn Write) -> std::io::Result<()> {
        self.tokens.feed(chunk, &mut self.sink).map_err(bad)?;
        out.write_all(&self.sink.out)?;
        self.sink.out.clear();
        Ok(())
    }

    /// Ends the answer, writing what is left to `out`.
    pub(crate) fn finish(&mut self, out: &mut dyn Write) -> std::io::Result<()> {
        self.tokens.finish(&mut self.sink).map_err(bad)?;
        match (self.sink.root_object, self.sink.root_written) {
            (Some(true), false) => self.sink.out.extend_from_slice(b"{}"),
            (Some(false), false) => self.sink.out.extend_from_slice(b"[]"),
            _ => {}
        }
        out.write_all(&self.sink.out)?;
        self.sink.out.clear();
        Ok(())
    }
}

fn bad(e: JsonError) -> std::io::Error {
    std::io::Error::other(e)
}

/// Whether `name` matches `glob`, `*` matching any run.
fn glob(glob: &str, name: &str) -> bool {
    match glob.split_once('*') {
        None => glob == name,
        Some((head, rest)) => {
            let Some(tail) = name.strip_prefix(head) else {
                return false;
            };
            (0..=tail.len())
                .filter(|&i| tail.is_char_boundary(i))
                .any(|i| self::glob(rest, &tail[i..]))
        }
    }
}

impl Sink {
    /// What the paths in `cursors` become past `key`.
    fn step(&self, cursors: &[Cursor], key: &str) -> Match {
        let mut m = Match::default();
        for &(p, i) in cursors {
            self.advance(p, i, key, &mut m);
        }
        m.cursors.sort_unstable();
        m.cursors.dedup();
        m
    }

    fn advance(&self, p: u16, i: u16, key: &str, m: &mut Match) {
        let Some(path) = self.paths.get(usize::from(p)) else {
            return;
        };
        let last = usize::from(i).saturating_add(1) >= path.len();
        match path.get(usize::from(i)) {
            None => {}
            Some(Seg::Any) if last => m.full = true,
            Some(Seg::Any) => {
                // ALLOC: one cursor, bounded by the paths and their segments.
                m.cursors.push((p, i));
                self.advance(p, i.saturating_add(1), key, m);
            }
            Some(Seg::Glob(g)) if glob(g, key) => {
                if last {
                    m.full = true;
                } else {
                    // ALLOC: one cursor, bounded by the paths and their segments.
                    m.cursors.push((p, i.saturating_add(1)));
                }
            }
            Some(Seg::Glob(_)) => {}
        }
    }

    /// Writes the brackets and keys of the frames not yet opened, then the
    /// comma and key of a value about to be written in the innermost one.
    fn open_to_value(&mut self) {
        let Self {
            stack, out, key, ..
        } = self;
        for i in 0..stack.len() {
            if stack[i].opened {
                continue;
            }
            if let Some(parent) = i.checked_sub(1).and_then(|j| stack.get_mut(j)) {
                if parent.written > 0 {
                    out.push(b',');
                }
                parent.written = parent.written.saturating_add(1);
            }
            if let Some(k) = &stack[i].key {
                let _ = write_str(&mut *out, k);
                out.push(b':');
            }
            out.push(if stack[i].object { b'{' } else { b'[' });
            stack[i].opened = true;
            self.root_written = true;
        }
        if let Some(top) = stack.last_mut() {
            if top.written > 0 {
                out.push(b',');
            }
            top.written = top.written.saturating_add(1);
            if let Some(k) = key.take() {
                let _ = write_str(&mut *out, &k);
                out.push(b':');
            }
        }
    }

    /// Writes one token of a passed value as JSON, with the commas between
    /// members and elements.
    fn emit(&mut self, token: Token<'_>) {
        let value_start =
            !matches!(token, Token::EndObject | Token::EndArray | Token::Key(_)) && !self.in_string;
        let member = matches!(token, Token::Key(_));
        if let Some((array, had)) = self.passing.last_mut()
            && ((value_start && *array) || member)
        {
            if *had {
                self.out.push(b',');
            }
            *had = true;
        }
        let out = &mut self.out;
        match token {
            Token::StartObject => {
                out.push(b'{');
                // ALLOC: one entry a nesting level inside a passed value.
                self.passing.push((false, false));
            }
            Token::StartArray => {
                out.push(b'[');
                // ALLOC: one entry a nesting level inside a passed value.
                self.passing.push((true, false));
            }
            Token::EndObject | Token::EndArray => {
                out.push(if token == Token::EndObject {
                    b'}'
                } else {
                    b']'
                });
                self.passing.pop();
            }
            Token::Key(k) => {
                let _ = write_str(&mut *out, k);
                out.push(b':');
            }
            Token::Str { text, last } => {
                let at = out.len();
                let _ = write_str(&mut *out, text);
                if self.in_string {
                    out.remove(at);
                }
                if !last {
                    out.pop();
                }
                self.in_string = !last;
            }
            Token::Number(n) => out.extend_from_slice(n.as_bytes()),
            Token::Bool(b) => out.extend_from_slice(if b { b"true" } else { b"false" }),
            Token::Null => out.extend_from_slice(b"null"),
        }
        if self.passing.is_empty() && !self.in_string {
            self.mode = Mode::Choose;
        }
    }

    /// The paths the next value in the innermost open frame meets.
    fn next_match(&mut self) -> Match {
        match self.stack.last() {
            Some(top) if !top.object => Match {
                // ALLOC: the frame's cursors, bounded by the paths.
                cursors: top.cursors.clone(),
                full: false,
            },
            _ => std::mem::take(&mut self.next),
        }
    }

    /// Decides what to do with a token that starts a value or ends a frame.
    fn choose(&mut self, token: Token<'_>) {
        match token {
            Token::Key(k) => {
                let cursors = self
                    .stack
                    .last()
                    .map(|f| f.cursors.as_slice())
                    .unwrap_or(&[]);
                self.next = self.step(cursors, k);
                // ALLOC: one key, bounded by the tokenizer's key limit.
                self.key = Some(k.to_owned());
            }
            Token::EndObject | Token::EndArray => {
                if let Some(frame) = self.stack.pop()
                    && frame.opened
                {
                    self.out.push(if frame.object { b'}' } else { b']' });
                }
                self.key = None;
            }
            _ => {
                let m = self.next_match();
                let container = matches!(token, Token::StartObject | Token::StartArray);
                if self.stack.is_empty() && self.root_object.is_none() && container {
                    self.root_object = Some(token == Token::StartObject);
                    // The root's own frame, opened when something is kept.
                    self.stack.push(Frame {
                        object: token == Token::StartObject,
                        opened: false,
                        written: 0,
                        cursors: m.cursors,
                        key: None,
                    });
                    return;
                }
                if m.full {
                    self.open_to_value();
                    self.mode = Mode::Pass;
                    self.emit(token);
                } else if container && !m.cursors.is_empty() {
                    // ALLOC: one frame a nesting level, bounded by the tokenizer's depth.
                    self.stack.push(Frame {
                        object: token == Token::StartObject,
                        opened: false,
                        written: 0,
                        cursors: m.cursors,
                        key: self.key.take(),
                    });
                } else if container {
                    self.key = None;
                    self.mode = Mode::Skip(1);
                } else {
                    self.key = None;
                    if let Token::Str { last: false, .. } = token {
                        self.mode = Mode::Skip(0);
                        self.in_string = true;
                    }
                }
            }
        }
    }
}

impl TokenSink for Sink {
    type Error = JsonError;

    fn token(&mut self, token: Token<'_>) -> Result<(), JsonError> {
        match self.mode {
            Mode::Choose => self.choose(token),
            Mode::Pass => self.emit(token),
            Mode::Skip(depth) => {
                let depth = match token {
                    Token::StartObject | Token::StartArray => depth.saturating_add(1),
                    Token::EndObject | Token::EndArray => depth.saturating_sub(1),
                    Token::Str { last, .. } => {
                        self.in_string = !last;
                        depth
                    }
                    _ => depth,
                };
                self.mode = if depth == 0 && !self.in_string {
                    Mode::Choose
                } else {
                    Mode::Skip(depth)
                };
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "filter_path_tests.rs"]
mod tests;
