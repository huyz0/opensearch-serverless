//! A streaming scan of a JSON response body for the documents it returns:
//! every object holding `_source` beside an `_index` (its own or the nearest
//! enclosing object's), at any depth, fed in chunks of any size. Inside a
//! `_source` it follows the dotted path of each leaf value and asks whether
//! that field is on record; it never looks for documents inside a `_source`.
//! Memory is bounded: a fixed frame stack, capped names and values.

pub use super::fields::Fields;

/// The deepest nesting followed; anything deeper is skipped unseen.
pub const MAX_DEPTH: usize = 64;

/// The longest `_index` or `_id` value kept; a longer one is not a name.
const NAME_CAP: usize = 256;

/// The longest dotted path followed inside a `_source`.
const PATH_CAP: usize = 1024;

/// The longest value kept for an event.
const VALUE_CAP: usize = 256;

/// What the scan asks of the compliance configuration, and where it sends a
/// document whose returned source holds a watched field.
pub trait Watch {
    /// Whether reads of `index` are watched at all.
    fn reads(&self, index: &str) -> bool;
    /// Whether reading the dotted `path` of `index` is on record.
    fn field(&self, index: &str, path: &str) -> bool;
    /// Whether the next document keeps the values of its watched fields.
    fn values(&self) -> bool;
    /// A document of `index` returned with at least one watched field.
    fn doc(&mut self, index: &str, id: Option<&str>, fields: &Fields);
}

fn at(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The key an object outside any `_source` last read.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Key {
    Other,
    Index,
    Id,
    Source,
}

/// A start and end in the scan's `names`.
type Span = (u32, u32);

/// One open object or array.
#[derive(Clone, Copy)]
struct Frame {
    obj: bool,
    expect_key: bool,
    key: Key,
    /// Inside a `_source`: keys extend the path rather than name documents.
    src: bool,
    /// The `_source` object itself: its end ends the document.
    root: bool,
    /// Where this frame's names begin in `names`.
    names: u32,
    index: Option<Span>,
    id: Option<Span>,
    /// The path length this frame's keys or elements extend.
    base: u32,
}

impl Frame {
    fn open(obj: bool, src: bool, root: bool, names: u32, base: u32) -> Self {
        let (key, index, id) = (Key::Other, None, None);
        Self {
            obj,
            expect_key: obj,
            key,
            src,
            root,
            names,
            index,
            id,
            base,
        }
    }
}

/// Where the string or scalar being read goes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Cap {
    None,
    /// A key outside any `_source`, into `key`.
    Key,
    /// A key inside a `_source`, onto `path`.
    Path,
    /// An `_index` or `_id` value, into `names`.
    Name(Key),
    /// A leaf of a `_source` on record; `true` keeps its value in `value`.
    Leaf(bool),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lex {
    Ws,
    /// Inside a string; the count of escape bytes still to come.
    Str(u8),
    Scalar,
}

/// The scan's state between chunks.
pub struct Scanner {
    frames: Vec<Frame>,
    names: Vec<u8>,
    key: Vec<u8>,
    path: Vec<u8>,
    value: Vec<u8>,
    /// The length of `value` at the last byte outside an escape.
    value_safe: usize,
    value_over: bool,
    lex: Lex,
    cap: Cap,
    name_start: usize,
    /// Nesting depth of a value being skipped unseen; 0 when none.
    skip: u32,
    doc_index: Vec<u8>,
    doc_id: Vec<u8>,
    doc_has_id: bool,
    values: bool,
    fields: Fields,
}

impl Default for Scanner {
    fn default() -> Self {
        Self::new()
    }
}

impl Scanner {
    /// A scan at the start of a body.
    #[must_use]
    pub fn new() -> Self {
        Self {
            // ALLOC: fixed caps, once a scanned response.
            frames: Vec::with_capacity(MAX_DEPTH),
            names: Vec::with_capacity(512),
            key: Vec::with_capacity(16),
            path: Vec::with_capacity(128),
            value: Vec::with_capacity(VALUE_CAP),
            value_safe: 0,
            value_over: false,
            lex: Lex::Ws,
            cap: Cap::None,
            name_start: 0,
            skip: 0,
            doc_index: Vec::with_capacity(NAME_CAP),
            doc_id: Vec::with_capacity(NAME_CAP),
            doc_has_id: false,
            values: false,
            fields: Fields::default(),
        }
    }

    /// Scans the next bytes of the body.
    pub fn feed<W: Watch>(&mut self, data: &[u8], watch: &mut W) {
        for &b in data {
            self.byte(b, watch);
        }
    }

    fn byte<W: Watch>(&mut self, b: u8, watch: &mut W) {
        match self.lex {
            Lex::Str(esc) => self.in_string(b, esc),
            Lex::Scalar => {
                if matches!(b, b',' | b'}' | b']' | b':' | b'"' | b'{' | b'[')
                    || b.is_ascii_whitespace()
                {
                    self.end_token();
                    self.lex = Lex::Ws;
                    self.structural(b, watch);
                } else {
                    self.take(b);
                }
            }
            Lex::Ws => self.structural(b, watch),
        }
    }

    fn in_string(&mut self, b: u8, esc: u8) {
        if esc == 0 && b == b'"' {
            self.take(b);
            self.lex = Lex::Ws;
            self.end_token();
            return;
        }
        let esc = match (esc, b) {
            (0, b'\\') => 1,
            (1, b'u') => 4,
            (0, _) => 0,
            (n, _) => n.saturating_sub(1),
        };
        self.lex = Lex::Str(esc);
        self.take(b);
        if esc == 0 && self.cap == Cap::Leaf(true) && !self.value_over {
            self.value_safe = self.value.len();
        }
    }

    /// Adds a byte of a string or scalar to wherever it goes.
    fn take(&mut self, b: u8) {
        if self.skip > 0 {
            return;
        }
        match self.cap {
            Cap::None | Cap::Leaf(false) => {}
            Cap::Key => {
                if self.key.len() < 16 {
                    self.key.push(b);
                }
            }
            Cap::Path => {
                if self.path.len() < PATH_CAP {
                    self.path.push(b);
                } else if self.path.last() != Some(&1) {
                    // A cut path still matches by its true prefix, never whole.
                    self.path.push(1);
                }
            }
            Cap::Name(_) => {
                if self.names.len().saturating_sub(self.name_start) <= NAME_CAP {
                    self.names.push(b);
                }
            }
            Cap::Leaf(true) => {
                if self.value.len() < VALUE_CAP {
                    self.value.push(b);
                } else {
                    self.value_over = true;
                }
            }
        }
    }

    fn structural<W: Watch>(&mut self, b: u8, watch: &mut W) {
        if self.skip > 0 {
            match b {
                b'{' | b'[' => self.skip = self.skip.saturating_add(1),
                b'}' | b']' => {
                    self.skip = self.skip.saturating_sub(1);
                }
                b'"' => self.lex = Lex::Str(0),
                _ => {}
            }
            return;
        }
        match b {
            b'{' | b'[' => self.open(b == b'{', watch),
            b'}' | b']' => self.close(watch),
            b'"' => {
                let key = self.frames.last().is_some_and(|f| f.obj && f.expect_key);
                if key {
                    self.start_key();
                } else {
                    self.start_leaf(watch);
                }
                self.lex = Lex::Str(0);
                self.take(b'"');
            }
            b',' => {
                if let Some(f) = self.frames.last_mut() {
                    f.expect_key = f.obj;
                }
            }
            b':' => {}
            b if b.is_ascii_whitespace() => {}
            b => {
                self.start_leaf(watch);
                self.lex = Lex::Scalar;
                self.take(b);
            }
        }
    }

    fn start_key(&mut self) {
        let Some(top) = self.frames.last() else {
            return;
        };
        if top.src {
            let base = top.base as usize;
            self.path.truncate(base);
            if base > 0 {
                self.path.push(b'.');
            }
            self.cap = Cap::Path;
        } else {
            self.key.clear();
            self.cap = Cap::Key;
        }
    }

    /// Where in `names` the nearest open object's `_index` is, with the
    /// `_id` beside it.
    fn named(&self) -> Option<(Span, Option<Span>)> {
        let f = self.frames.iter().rev().find(|f| f.index.is_some())?;
        Some((f.index?, f.id))
    }

    fn name(&self, (a, b): Span) -> &[u8] {
        self.names.get(a as usize..b as usize).unwrap_or_default()
    }

    fn start_leaf<W: Watch>(&mut self, watch: &W) {
        self.cap = Cap::None;
        let Some(top) = self.frames.last() else {
            return;
        };
        if top.src {
            if !top.obj {
                self.path.truncate(top.base as usize);
            }
            let path = std::str::from_utf8(&self.path).unwrap_or_default();
            let index = std::str::from_utf8(&self.doc_index).unwrap_or_default();
            if watch.field(index, path) {
                self.cap = Cap::Leaf(self.values);
                self.value.clear();
                self.value_safe = 0;
                self.value_over = false;
            }
        } else if top.obj && matches!(top.key, Key::Index | Key::Id) {
            self.cap = Cap::Name(top.key);
            self.name_start = self.names.len();
        }
    }

    fn end_token(&mut self) {
        let cap = std::mem::replace(&mut self.cap, Cap::None);
        match cap {
            Cap::None => {}
            Cap::Key => {
                let key = match self.key.as_slice() {
                    b"\"_index\"" => Key::Index,
                    b"\"_id\"" => Key::Id,
                    b"\"_source\"" => Key::Source,
                    _ => Key::Other,
                };
                if let Some(f) = self.frames.last_mut() {
                    f.key = key;
                    f.expect_key = false;
                }
            }
            Cap::Path => {
                // The path holds the key with its quotes; drop them.
                if let Some(f) = self.frames.last_mut() {
                    f.expect_key = false;
                    let base = f.base as usize;
                    let start = if base > 0 {
                        base.saturating_add(1)
                    } else {
                        base
                    };
                    unquote(&mut self.path, start);
                }
            }
            Cap::Name(which) => self.end_name(which),
            Cap::Leaf(keep) => self.end_leaf(keep),
        }
    }

    fn end_name(&mut self, which: Key) {
        let start = self.name_start;
        let len = self.names.len().saturating_sub(start);
        let quoted =
            len >= 2 && self.names.get(start) == Some(&b'"') && self.names.last() == Some(&b'"');
        if !quoted || len.saturating_sub(2) > NAME_CAP {
            self.names.truncate(start);
            return;
        }
        let range = (
            at(start.saturating_add(1)),
            at(self.names.len().saturating_sub(1)),
        );
        if let Some(f) = self.frames.last_mut() {
            match which {
                Key::Index => f.index = Some(range),
                _ => f.id = Some(range),
            }
        }
    }

    fn end_leaf(&mut self, keep: bool) {
        if !keep {
            self.fields.add(&self.path, None);
            return;
        }
        if self.value_over {
            if self.value.first() == Some(&b'"') {
                let mut cut = self.value_safe;
                if let Err(e) = std::str::from_utf8(&self.value[..cut]) {
                    cut = e.valid_up_to();
                }
                self.value.truncate(cut);
                self.value.push(b'"');
            } else {
                self.value.clear();
            }
        }
        self.fields.add(&self.path, Some(&self.value));
    }

    fn open<W: Watch>(&mut self, obj: bool, watch: &mut W) {
        let names = at(self.names.len());
        let Some(top) = self.frames.last().copied() else {
            self.push(Frame::open(obj, false, false, names, 0));
            return;
        };
        if self.frames.len() >= MAX_DEPTH {
            self.skip = 1;
            return;
        }
        if top.src {
            if !top.obj {
                self.path.truncate(top.base as usize);
            }
            let base = at(self.path.len());
            self.push(Frame::open(obj, true, false, names, base));
            return;
        }
        if top.obj && top.key == Key::Source && obj {
            self.begin_doc(watch, names);
            return;
        }
        self.push(Frame::open(obj, false, false, names, 0));
    }

    fn begin_doc<W: Watch>(&mut self, watch: &mut W, names: u32) {
        let Some((index, id)) = self.named() else {
            self.skip = 1;
            return;
        };
        let watched = std::str::from_utf8(self.name(index)).is_ok_and(|i| watch.reads(i));
        if !watched {
            self.skip = 1;
            return;
        }
        self.doc_index.clear();
        // ALLOC: none: NAME_CAP reserved by Scanner::new bounds both names.
        self.doc_index.extend_from_slice(
            self.names
                .get(index.0 as usize..index.1 as usize)
                .unwrap_or_default(),
        );
        self.doc_id.clear();
        self.doc_has_id = id.is_some();
        if let Some((a, b)) = id {
            self.doc_id
                .extend_from_slice(self.names.get(a as usize..b as usize).unwrap_or_default());
        }
        self.values = watch.values();
        self.fields.clear();
        self.path.clear();
        self.push(Frame::open(true, true, true, names, 0));
    }

    fn push(&mut self, frame: Frame) {
        // ALLOC: within MAX_DEPTH, reserved by Scanner::new.
        self.frames.push(frame);
    }

    fn close<W: Watch>(&mut self, watch: &mut W) {
        let Some(frame) = self.frames.pop() else {
            return;
        };
        self.names.truncate(frame.names as usize);
        if frame.root && !self.fields.is_empty() {
            let index = std::str::from_utf8(&self.doc_index).unwrap_or_default();
            let id = self
                .doc_has_id
                .then(|| std::str::from_utf8(&self.doc_id).unwrap_or_default());
            watch.doc(index, id, &self.fields);
            self.fields.clear();
        }
    }
}

/// Drops the quotes around the key that starts at `start` of `path`.
fn unquote(path: &mut Vec<u8>, start: usize) {
    if path.get(start) == Some(&b'"') {
        path.remove(start);
    }
    if path.last() == Some(&b'"') {
        path.pop();
    }
}

#[cfg(test)]
#[path = "scan_tests.rs"]
mod tests;
