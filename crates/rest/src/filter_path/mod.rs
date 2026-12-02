//! Keeps only the named parts of a JSON document as it streams: `filter_path`
//! on an answer, and `_source` includes and excludes on a stored document.
//!
//! Follows `FilterPath` and `FilterPathBasedFilter`
//! (libs/core/src/main/java/org/opensearch/core/xcontent/filtering/) at
//! huyz0/OpenSearch@49f238ed: dotted paths, each segment a name or a glob
//! with `*`, and `**` for any number of levels. A value is kept when an
//! include path ends on it (or there are none) and no exclude path does.
//! Arrays are looked through; an object or array left with nothing in it is
//! dropped unless it was kept whole and only excludes pruned it; a document
//! with nothing left is `{}`. The document streams through token by token,
//! so it is never held whole: the state is one frame a nesting level and
//! the paths still alive at it.

mod sink;

use std::io::Write;

use crate::error::RestError;
use crate::json::{JsonError, Limits, Tokenizer};
use sink::Sink;

/// The most paths one filter holds.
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

/// A filter and its streaming state, for one document.
#[derive(Debug)]
pub struct Filter {
    tokens: Tokenizer,
    sink: Sink,
}

fn refuse(reason: &str) -> RestError {
    RestError::illegal_argument(reason)
}

/// `path` split into segments.
fn segments(path: &str) -> Result<Vec<Seg>, RestError> {
    let segs: Vec<Seg> = path
        .split('.')
        .map(|s| match s {
            "**" => Seg::Any,
            // ALLOC: one segment.
            s => Seg::Glob(s.to_owned()),
        })
        // ALLOC: the segments of one path, bounded below.
        .collect();
    if segs.len() > MAX_SEGMENTS {
        return Err(refuse("a filter path has more than 32 segments"));
    }
    Ok(segs)
}

impl Filter {
    /// The `filter_path` `spec`: comma-separated paths, an exclude written
    /// with a leading `-`; nothing when it names no path.
    ///
    /// # Errors
    ///
    /// 400 for more than 64 paths or a path of more than 32 segments.
    pub fn parse(spec: &str) -> Result<Option<Self>, RestError> {
        // ALLOC: the names in the parameter, bounded by its length.
        let (excludes, includes): (Vec<&str>, Vec<&str>) = spec
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty() && *p != "-")
            .partition(|p| p.starts_with('-'));
        // ALLOC: the excludes without their marks, bounded as above.
        let excludes: Vec<&str> = excludes.iter().map(|p| &p[1..]).collect();
        Self::new(&includes, &excludes)
    }

    /// The filter keeping what `includes` name (everything when none) less
    /// what `excludes` name; nothing when both are empty.
    ///
    /// # Errors
    ///
    /// 400 for more than 64 paths or a path of more than 32 segments.
    pub fn new(includes: &[&str], excludes: &[&str]) -> Result<Option<Self>, RestError> {
        if includes.len().saturating_add(excludes.len()) > MAX_PATHS {
            return Err(refuse("a filter names more than 64 paths"));
        }
        if includes.is_empty() && excludes.is_empty() {
            return Ok(None);
        }
        let parse = |ps: &[&str]| {
            ps.iter()
                .map(|p| segments(p))
                .collect::<Result<Vec<_>, _>>()
        };
        let limits = Limits {
            max_key_bytes: 1 << 16,
            string_chunk: 8 << 10,
            ..Limits::default()
        };
        Ok(Some(Self {
            tokens: Tokenizer::new(limits),
            sink: Sink::new(parse(includes)?, parse(excludes)?),
        }))
    }

    /// Filters `chunk`, writing what is kept to `out`.
    ///
    /// # Errors
    ///
    /// A chunk that is not JSON, or a write failure.
    pub fn feed(&mut self, chunk: &[u8], out: &mut dyn Write) -> std::io::Result<()> {
        self.tokens.feed(chunk, &mut self.sink).map_err(bad)?;
        self.sink.drain(out)
    }

    /// Ends the document, writing what is left to `out`.
    ///
    /// # Errors
    ///
    /// A document left unfinished, or a write failure.
    pub fn finish(&mut self, out: &mut dyn Write) -> std::io::Result<()> {
        self.tokens.finish(&mut self.sink).map_err(bad)?;
        self.sink.close_root();
        self.sink.drain(out)
    }

    /// Filters a whole document held in memory.
    ///
    /// # Errors
    ///
    /// A document that is not JSON, or a write failure.
    pub fn apply(mut self, doc: &[u8], out: &mut dyn Write) -> std::io::Result<()> {
        self.feed(doc, out)?;
        self.finish(out)
    }
}

fn bad(e: JsonError) -> std::io::Error {
    std::io::Error::other(e)
}

/// Whether `name` matches `glob`, `*` matching any run.
fn glob(glob: &str, name: &str) -> bool {
    // Iterative two-pointer match over bytes (`*` is ASCII, so a literal
    // byte run matches exactly what a character run would): at most
    // pattern x name steps, no recursion.
    let (pattern, text) = (glob.as_bytes(), name.as_bytes());
    let (mut p, mut t) = (0usize, 0usize);
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, t));
                p = p.saturating_add(1);
            }
            Some(c) if text.get(t) == Some(c) => {
                p = p.saturating_add(1);
                t = t.saturating_add(1);
            }
            _ => match star {
                Some((sp, st)) => {
                    p = sp.saturating_add(1);
                    t = st.saturating_add(1);
                    star = Some((sp, t));
                }
                None => return false,
            },
        }
    }
    pattern
        .get(p..)
        .unwrap_or_default()
        .iter()
        .all(|&c| c == b'*')
}

#[cfg(test)]
mod tests;
