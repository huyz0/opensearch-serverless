//! The filter's decisions, token by token.

use std::io::Write;

use super::{Seg, glob};
use crate::json::{JsonError, Token, TokenSink};
use crate::json_out::write_str;

/// Where one path has got to: its index and the segment the next key meets.
type Cursor = (u16, u16);

/// What the paths say of the next value.
#[derive(Clone, Debug, Default)]
struct Match {
    /// The include paths alive below it.
    inc: Vec<Cursor>,
    /// The exclude paths alive below it.
    exc: Vec<Cursor>,
    /// Whether it is kept: an include path ended on it or above it, or
    /// there are none.
    kept: bool,
    /// Whether an exclude path ended on it.
    dropped: bool,
}

/// One open object or array the document has not finished.
#[derive(Debug)]
struct Frame {
    object: bool,
    /// Whether its opening bracket has been written.
    opened: bool,
    /// The members or elements written so far.
    written: usize,
    /// What its members' keys (or its elements) meet.
    paths: Match,
    /// Its key in the parent object, when there is one.
    key: Option<String>,
}

/// What the filter does with the tokens of the value now streaming.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    /// Deciding token by token.
    Choose,
    /// Inside a value kept whole: everything is written.
    Pass,
    /// Inside a value dropped: nothing is written; the depth counts its
    /// open brackets.
    Skip(usize),
}

/// The decisions, fed by the tokenizer.
#[derive(Debug)]
pub(super) struct Sink {
    includes: Vec<Vec<Seg>>,
    excludes: Vec<Vec<Seg>>,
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

/// One cursor at the start of each of `n` paths.
fn starts(n: usize) -> Vec<Cursor> {
    (0..n)
        .map(|p| (u16::try_from(p).unwrap_or(u16::MAX), 0))
        // ALLOC: one cursor a path, at most MAX_PATHS.
        .collect()
}

/// What the cursors in `from` over `paths` become past `key`: the cursors
/// alive below it, and whether a path ended on it.
fn step(paths: &[Vec<Seg>], from: &[Cursor], key: &str) -> (Vec<Cursor>, bool) {
    // ALLOC: the cursors alive, bounded by the paths and their segments.
    let mut alive = Vec::new();
    let mut ended = false;
    for &(p, i) in from {
        advance(paths, p, i, key, &mut alive, &mut ended);
    }
    alive.sort_unstable();
    alive.dedup();
    (alive, ended)
}

fn advance(
    paths: &[Vec<Seg>],
    p: u16,
    i: u16,
    key: &str,
    alive: &mut Vec<Cursor>,
    ended: &mut bool,
) {
    let Some(path) = paths.get(usize::from(p)) else {
        return;
    };
    let last = usize::from(i).saturating_add(1) >= path.len();
    match path.get(usize::from(i)) {
        None => {}
        Some(Seg::Any) if last => *ended = true,
        Some(Seg::Any) => {
            // ALLOC: one cursor, bounded by the paths and their segments.
            alive.push((p, i));
            advance(paths, p, i.saturating_add(1), key, alive, ended);
        }
        Some(Seg::Glob(g)) if glob(g, key) => {
            if last {
                *ended = true;
            } else {
                // ALLOC: one cursor, bounded by the paths and their segments.
                alive.push((p, i.saturating_add(1)));
            }
        }
        Some(Seg::Glob(_)) => {}
    }
}

impl Sink {
    pub(super) fn new(includes: Vec<Vec<Seg>>, excludes: Vec<Vec<Seg>>) -> Self {
        let next = Match {
            inc: starts(includes.len()),
            exc: starts(excludes.len()),
            kept: includes.is_empty(),
            dropped: false,
        };
        Self {
            includes,
            excludes,
            // ALLOC: one frame a nesting level, bounded by the tokenizer's depth.
            stack: Vec::new(),
            next,
            key: None,
            mode: Mode::Choose,
            // ALLOC: one entry a nesting level inside a passed value.
            passing: Vec::new(),
            in_string: false,
            root_object: None,
            root_written: false,
            // ALLOC: the filtered bytes of one chunk.
            out: Vec::new(),
        }
    }

    /// Writes what has been decided to `out`.
    pub(super) fn drain(&mut self, out: &mut dyn Write) -> std::io::Result<()> {
        out.write_all(&self.out)?;
        self.out.clear();
        Ok(())
    }

    /// Writes `{}` (or `[]`) when the document kept nothing.
    pub(super) fn close_root(&mut self) {
        match (self.root_object, self.root_written) {
            (Some(true), false) => self.out.extend_from_slice(b"{}"),
            (Some(false), false) => self.out.extend_from_slice(b"[]"),
            _ => {}
        }
    }

    /// What the paths of the innermost frame say of its member `key`.
    fn member(&self, key: &str) -> Match {
        let Some(top) = self.stack.last() else {
            return Match::default();
        };
        let (exc, dropped) = step(&self.excludes, &top.paths.exc, key);
        let (inc, ended) = if top.paths.kept {
            // ALLOC: none; an empty list.
            (Vec::new(), true)
        } else {
            step(&self.includes, &top.paths.inc, key)
        };
        Match {
            inc,
            exc,
            kept: ended,
            dropped,
        }
    }

    /// What the next value meets: an array's element meets what the array
    /// does; a member or the root what was worked out for it.
    fn next_match(&mut self) -> Match {
        match self.stack.last() {
            // ALLOC: the frame's cursors, bounded by the paths.
            Some(top) if !top.object => top.paths.clone(),
            _ => std::mem::take(&mut self.next),
        }
    }

    /// Writes the brackets and keys of the frames not yet opened.
    fn open_frames(&mut self) {
        let Self { stack, out, .. } = self;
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
    }

    /// Opens the frames, then writes the comma and key of a value about to
    /// be written in the innermost one.
    fn open_to_value(&mut self) {
        self.open_frames();
        let Self {
            stack, out, key, ..
        } = self;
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

    /// Writes one token of a passed value, with the commas between members
    /// and elements.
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
            Token::StartObject | Token::StartArray => {
                let array = token == Token::StartArray;
                out.push(if array { b'[' } else { b'{' });
                // ALLOC: one entry a nesting level inside a passed value.
                self.passing.push((array, false));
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

    /// Pushes a frame for a container some path goes into; a kept one is
    /// opened at once, so excludes pruning it leave it empty, not gone.
    fn push(&mut self, object: bool, paths: Match) {
        let kept = paths.kept;
        // ALLOC: one frame a nesting level, bounded by the tokenizer's depth.
        self.stack.push(Frame {
            object,
            opened: false,
            written: 0,
            paths,
            key: self.key.take(),
        });
        if kept {
            self.open_frames();
        }
    }

    /// Decides what to do with a token that starts a value or ends a frame.
    fn choose(&mut self, token: Token<'_>) {
        match token {
            Token::Key(k) => {
                self.next = self.member(k);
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
                let object = token == Token::StartObject;
                if self.stack.is_empty() && self.root_object.is_none() && container {
                    self.root_object = Some(object);
                    self.push(object, m);
                } else if m.dropped {
                    self.skip(container, token);
                } else if m.kept && m.exc.is_empty() {
                    self.open_to_value();
                    self.mode = Mode::Pass;
                    self.emit(token);
                } else if container && (m.kept || !m.inc.is_empty()) {
                    self.push(object, m);
                } else if m.kept {
                    // A scalar under excludes that cannot reach inside it.
                    self.open_to_value();
                    self.mode = Mode::Pass;
                    self.emit(token);
                } else {
                    self.skip(container, token);
                }
            }
        }
    }

    /// Drops the value `token` starts.
    fn skip(&mut self, container: bool, token: Token<'_>) {
        self.key = None;
        if container {
            self.mode = Mode::Skip(1);
        } else if let Token::Str { last: false, .. } = token {
            self.mode = Mode::Skip(0);
            self.in_string = true;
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
