//! A shape object as Jackson streams it, and `XContentSubParser`'s view of
//! it: `GeoJsonParser` reads the object token by token through a sub-parser
//! that stops at the object's end, nested once for each shape of a
//! collection.

use super::MAX_NESTING;
use crate::mapping::MappingError;
use crate::mapping::json::Json;

/// A token, as `XContentParser.Token` names it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Tok<'a> {
    StartObject,
    EndObject,
    StartArray,
    EndArray,
    Field(&'a str),
    Str(&'a str),
    /// A number, as written.
    Num(&'a str),
    Bool(bool),
    Null,
}

impl Tok<'_> {
    fn name(self) -> &'static str {
        match self {
            Tok::StartObject => "START_OBJECT",
            Tok::EndObject => "END_OBJECT",
            Tok::StartArray => "START_ARRAY",
            Tok::EndArray => "END_ARRAY",
            Tok::Field(_) => "FIELD_NAME",
            Tok::Str(_) => "VALUE_STRING",
            Tok::Num(_) => "VALUE_NUMBER",
            Tok::Bool(_) => "VALUE_BOOLEAN",
            Tok::Null => "VALUE_NULL",
        }
    }
}

/// The tokens of `value`, in order.
fn flatten<'a>(value: &'a Json, depth: usize, out: &mut Vec<Tok<'a>>) -> Result<(), MappingError> {
    if depth > MAX_NESTING {
        return Err(MappingError::unsupported(
            "a geo_shape nested more than 100 levels deep",
        ));
    }
    let deeper = depth.saturating_add(1);
    // ALLOC: one token a JSON token of the shape, bounded by the value's bytes.
    match value {
        Json::Obj(members) => {
            out.push(Tok::StartObject);
            for (key, member) in members {
                out.push(Tok::Field(key));
                flatten(member, deeper, out)?;
            }
            out.push(Tok::EndObject);
        }
        Json::Arr(items) => {
            out.push(Tok::StartArray);
            for item in items {
                flatten(item, deeper, out)?;
            }
            out.push(Tok::EndArray);
        }
        Json::Str(s) => out.push(Tok::Str(s)),
        Json::Num(n) => out.push(Tok::Num(n)),
        Json::Bool(b) => out.push(Tok::Bool(*b)),
        Json::Null => out.push(Tok::Null),
    }
    Ok(())
}

/// The token stream, on the shape's first token, and the levels of the
/// sub-parsers open over it, outermost first.
pub(super) struct Stream<'a> {
    toks: Vec<Tok<'a>>,
    at: usize,
    levels: Vec<usize>,
}

impl<'a> Stream<'a> {
    /// The stream of `value`, on its first token.
    pub(super) fn new(value: &'a Json) -> Result<Self, MappingError> {
        // ALLOC: one token a JSON token of the shape, bounded by the value's bytes.
        let mut toks = Vec::new();
        flatten(value, 0, &mut toks)?;
        Ok(Self {
            toks,
            at: 0,
            // ALLOC: one level a nested shape, at most MAX_NESTING.
            levels: Vec::new(),
        })
    }

    /// `currentToken`.
    pub(super) fn current(&self) -> Option<Tok<'a>> {
        self.toks.get(self.at).copied()
    }

    /// `nextToken` of the innermost sub-parser: `None` once it has passed
    /// its object's end.
    pub(super) fn next(&mut self) -> Option<Tok<'a>> {
        if self.levels.contains(&0) {
            return None;
        }
        self.at = self.at.saturating_add(1);
        let tok = self.current()?;
        for level in &mut self.levels {
            match tok {
                Tok::StartObject | Tok::StartArray => *level = level.saturating_add(1),
                Tok::EndObject | Tok::EndArray => *level = level.saturating_sub(1),
                _ => {}
            }
        }
        Some(tok)
    }

    /// `new XContentSubParser(parser)`, on an object's start.
    pub(super) fn open(&mut self) {
        // ALLOC: one level a nested shape, at most MAX_NESTING.
        self.levels.push(1);
    }

    /// The sub-parser's `close`: the rest of its object skipped.
    pub(super) fn close(&mut self) {
        while self.next().is_some() {}
        self.levels.pop();
    }

    /// `skipChildren`: on an object's or array's start, to its end.
    pub(super) fn skip_children(&mut self) {
        if !matches!(self.current(), Some(Tok::StartObject | Tok::StartArray)) {
            return;
        }
        let mut depth = 1usize;
        while depth > 0 {
            match self.next() {
                Some(Tok::StartObject | Tok::StartArray) => depth = depth.saturating_add(1),
                Some(Tok::EndObject | Tok::EndArray) => depth = depth.saturating_sub(1),
                Some(_) => {}
                None => return,
            }
        }
    }

    /// `text()` of the current token: a value's text; Java's
    /// `IllegalStateException` for any other token.
    pub(super) fn text(&self) -> Result<&'a str, MappingError> {
        match self.current() {
            Some(Tok::Str(s) | Tok::Num(s)) => Ok(s),
            Some(Tok::Bool(true)) => Ok("true"),
            Some(Tok::Bool(false)) => Ok("false"),
            other => {
                let name = other.map_or("null", Tok::name);
                // ALLOC: error path; one message.
                Err(MappingError::illegal_state(&format!(
                    "Can't get text on a {name}"
                )))
            }
        }
    }
}
