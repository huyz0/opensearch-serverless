//! A search body's tokens, recorded once from the streaming tokenizer and
//! then read back by a pull parser shaped like `XContentParser`.
//!
//! OpenSearch's query parsers pull tokens (`nextToken`, `currentName`,
//! `text`, `getTokenLocation`), while `oss_rest::json::Tokenizer` pushes
//! them as body chunks arrive. [`Recorder`] is the tokenizer's sink: it keeps
//! each token's kind, location and text in two flat buffers, bounded by
//! [`Recorder::new`]'s limit, so no JSON tree and no copy of the body is
//! built. [`Parser`] then walks them as Jackson's parser would, and the
//! ported parsers read like their Java originals.

use std::cell::RefCell;

use oss_rest::json::{JsonError, Location, Token, TokenSink};

use crate::dsl::error::DslError;

/// A token's kind, `XContentParser.Token` without the value subtypes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `START_OBJECT`
    StartObject,
    /// `END_OBJECT`
    EndObject,
    /// `START_ARRAY`
    StartArray,
    /// `END_ARRAY`
    EndArray,
    /// `FIELD_NAME`
    FieldName,
    /// `VALUE_STRING`
    String,
    /// `VALUE_NUMBER`
    Number,
    /// `VALUE_BOOLEAN`
    Bool,
    /// `VALUE_NULL`
    Null,
}

impl Kind {
    /// `Token.isValue()`.
    pub fn is_value(self) -> bool {
        matches!(self, Kind::String | Kind::Number | Kind::Bool | Kind::Null)
    }

    /// The name Jackson's `JsonToken` prints, as OpenSearch's messages show it.
    pub fn name(self) -> &'static str {
        match self {
            Kind::StartObject => "START_OBJECT",
            Kind::EndObject => "END_OBJECT",
            Kind::StartArray => "START_ARRAY",
            Kind::EndArray => "END_ARRAY",
            Kind::FieldName => "FIELD_NAME",
            Kind::String => "VALUE_STRING",
            Kind::Number => "VALUE_NUMBER",
            Kind::Bool => "VALUE_BOOLEAN",
            Kind::Null => "VALUE_NULL",
        }
    }
}

/// One recorded token: its kind, where it starts, and its text as a range
/// of the recorder's text buffer (a key, a string, a number, `true` or
/// `false`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Tok {
    kind: Kind,
    line: u32,
    column: u32,
    start: u32,
    end: u32,
}

/// What one recorded token costs, for the limit.
pub(crate) const TOKEN_BYTES: usize = std::mem::size_of::<Tok>();

/// The tokenizer's sink: records every token, within a byte limit.
#[derive(Debug)]
pub struct Recorder {
    tokens: Vec<Tok>,
    text: String,
    /// Where the string being received in pieces starts.
    open_string: Option<u32>,
    limit: usize,
    /// How deeply the body this recording was decoded from had nested its
    /// containers where it held it: zero for a request's own body.
    depth_base: usize,
}

impl Recorder {
    /// A recorder that refuses a body whose tokens and text would take more
    /// than `limit` bytes.
    pub fn new(limit: usize) -> Self {
        Self {
            // ALLOC: grows with the body, at most `limit` bytes (checked per token).
            tokens: Vec::new(),
            // ALLOC: grows with the body, at most `limit` bytes (checked per token).
            text: String::new(),
            open_string: None,
            limit,
            depth_base: 0,
        }
    }

    /// A recorder for a body held inside another one (a `wrapper` query's
    /// source), at `depth_base` containers deep there: the parsers' depth
    /// counts on from it, so nesting bodies never nests deeper than one.
    pub fn nested(limit: usize, depth_base: usize) -> Self {
        Self {
            depth_base,
            ..Self::new(limit)
        }
    }

    /// How many more bytes of tokens and text this recording may take.
    pub fn remaining(&self) -> usize {
        self.limit.saturating_sub(self.used())
    }

    /// The bytes the recording holds now: what the caller charges to the
    /// request's memory reservation.
    pub fn bytes(&self) -> usize {
        self.tokens
            .capacity()
            .saturating_mul(TOKEN_BYTES)
            .saturating_add(self.text.capacity())
    }

    /// The most [`Self::bytes`] can reach once `input` more bytes of body
    /// are fed: what a caller reserves before feeding them. Each token takes
    /// at least one byte of input (and the last may end at the finish), and
    /// each byte adds at most one byte of text; a growing buffer at most
    /// doubles past what it needs, and nothing grows past the limit.
    pub fn bytes_after(&self, input: usize) -> usize {
        let grown = |len: usize, cap: usize, more: usize, most: usize| {
            let needed = len.saturating_add(more).min(most);
            if needed <= cap {
                cap
            } else {
                needed.saturating_mul(2).max(8)
            }
        };
        let most_tokens = (self.limit / TOKEN_BYTES).saturating_add(1);
        let tokens = grown(
            self.tokens.len(),
            self.tokens.capacity(),
            input.saturating_add(1),
            most_tokens,
        );
        let text = grown(self.text.len(), self.text.capacity(), input, self.limit);
        tokens.saturating_mul(TOKEN_BYTES).saturating_add(text)
    }

    /// Whether nothing was recorded (an empty or whitespace-only body).
    pub fn is_empty(&self) -> bool {
        self.tokens.is_empty()
    }

    /// A parser over what was recorded.
    pub fn parser(&self) -> Parser<'_> {
        Parser {
            rec: self,
            pos: None,
            open: 0,
            name: RefCell::new(None),
            top: std::cell::Cell::new(false),
            host: None,
        }
    }

    /// A parser over what was recorded that leans on `host` for what the
    /// request lends its parse: the memory a query decodes into (a
    /// `wrapper`'s source) and the documents a `terms` lookup reads.
    pub fn parser_hosted<'r>(&'r self, host: Host<'r>) -> Parser<'r> {
        Parser {
            host: Some(host),
            ..self.parser()
        }
    }

    fn used(&self) -> usize {
        self.tokens
            .len()
            .saturating_add(1)
            .saturating_mul(TOKEN_BYTES)
            .saturating_add(self.text.len())
    }

    fn check(&self, more: usize) -> Result<(), DslError> {
        if self.used().saturating_add(more) > self.limit {
            return Err(DslError::TooLarge { limit: self.limit });
        }
        Ok(())
    }

    fn text_end(&self) -> u32 {
        u32::try_from(self.text.len()).unwrap_or(u32::MAX)
    }

    fn push(&mut self, kind: Kind, at: Location, start: u32) {
        self.tokens.push(Tok {
            kind,
            line: u32::try_from(at.line).unwrap_or(u32::MAX),
            column: u32::try_from(at.column).unwrap_or(u32::MAX),
            start,
            end: self.text_end(),
        });
    }
}

impl From<JsonError> for DslError {
    fn from(e: JsonError) -> Self {
        DslError::Json(e)
    }
}

impl TokenSink for Recorder {
    type Error = DslError;

    fn token(&mut self, token: Token<'_>) -> Result<(), DslError> {
        self.token_at(token, Location::default())
    }

    fn token_at(&mut self, token: Token<'_>, at: Location) -> Result<(), DslError> {
        let text = match token {
            Token::Key(t) | Token::Number(t) => t,
            Token::Str { text, .. } => text,
            Token::Bool(true) => "true",
            Token::Bool(false) => "false",
            _ => "",
        };
        self.check(text.len())?;
        let start = match token {
            Token::Str { .. } => *self.open_string.get_or_insert(self.text_end()),
            _ => self.text_end(),
        };
        self.text.push_str(text);
        let kind = match token {
            Token::StartObject => Kind::StartObject,
            Token::EndObject => Kind::EndObject,
            Token::StartArray => Kind::StartArray,
            Token::EndArray => Kind::EndArray,
            Token::Key(_) => Kind::FieldName,
            Token::Str { last: false, .. } => return Ok(()),
            Token::Str { last: true, .. } => {
                self.open_string = None;
                Kind::String
            }
            Token::Number(_) => Kind::Number,
            Token::Bool(_) => Kind::Bool,
            Token::Null => Kind::Null,
        };
        self.push(kind, at, start);
        Ok(())
    }
}

/// What a request lends its parse: its memory reservation, charged for
/// what a query decodes or reads while it is parsed (a `wrapper` query's
/// held source, a `terms` lookup's document), and the document reads a
/// `terms` lookup makes.
pub trait ParseHost {
    /// Reserves `bytes` more, or refuses with the failure to answer.
    ///
    /// # Errors
    ///
    /// The reservation's refusal, as the request answers it.
    fn reserve(&mut self, bytes: usize) -> Result<(), DslError>;

    /// Gives back `bytes` of what [`ParseHost::reserve`] took.
    fn release(&mut self, bytes: usize);

    /// The `_source` of document `id` of `index`, read as a realtime get
    /// with `routing` reads it; `None` when there is no such document. A
    /// host that reads no documents refuses.
    ///
    /// # Errors
    ///
    /// The get's failure, or the refusal of a host that reads none.
    fn fetch_source(
        &mut self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Vec<u8>>, DslError> {
        let _ = (index, id, routing);
        Err(DslError::unsupported("the [terms] lookup here"))
    }
}

/// A parser's [`ParseHost`] and the `terms` lookups of its parse, shared
/// by the parsers of the bodies decoded from its recording.
#[derive(Clone, Copy)]
pub struct Host<'r> {
    /// What the request lends the parse.
    pub host: &'r RefCell<dyn ParseHost + 'r>,
    /// The lookups the parse asks for, or answers from.
    pub lookups: &'r RefCell<crate::dsl::queries::terms_lookup::Lookups>,
}

impl Host<'_> {
    /// [`ParseHost::reserve`].
    ///
    /// # Errors
    ///
    /// The reservation's refusal.
    pub fn reserve(&self, bytes: usize) -> Result<(), DslError> {
        self.host.borrow_mut().reserve(bytes)
    }

    /// [`ParseHost::release`].
    pub fn release(&self, bytes: usize) {
        self.host.borrow_mut().release(bytes);
    }
}

impl std::fmt::Debug for Host<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Host")
    }
}

/// A pull parser over a [`Recorder`]'s tokens, after `XContentParser`.
#[derive(Clone, Debug)]
pub struct Parser<'r> {
    rec: &'r Recorder,
    /// The current token; `None` before the first `next_token`.
    pos: Option<usize>,
    /// The containers opened and not yet closed before the current token.
    open: usize,
    /// The `_name` the query just parsed carried, taken by `parse_inner`.
    name: RefCell<Option<String>>,
    /// Whether the query about to be parsed is the search's top-level one.
    top: std::cell::Cell<bool>,
    /// What the request lends the parse; none where a query that needs it
    /// is refused.
    host: Option<Host<'r>>,
}

impl<'r> Parser<'r> {
    /// Keeps the `_name` of the query being parsed for [`Parser::take_name`].
    pub fn set_name(&self, name: String) {
        *self.name.borrow_mut() = Some(name);
    }

    /// Marks the next query parsed as the search's top-level one.
    pub fn mark_top(&self) {
        self.top.set(true);
    }

    /// Whether the query now being parsed is the top-level one; read once,
    /// so every query inside it reads false.
    pub fn take_top(&self) -> bool {
        self.top.replace(false)
    }

    /// The `_name` the query just parsed carried, once.
    pub fn take_name(&self) -> Option<String> {
        self.name.borrow_mut().take()
    }

    fn tok(&self, at: usize) -> Option<&'r Tok> {
        self.rec.tokens.get(at)
    }

    fn current(&self) -> Option<&'r Tok> {
        self.pos.and_then(|p| self.tok(p))
    }

    /// `nextToken()`: advances, `None` past the end.
    pub fn next_token(&mut self) -> Option<Kind> {
        match self.current_token() {
            Some(Kind::StartObject | Kind::StartArray) => self.open = self.open.saturating_add(1),
            Some(Kind::EndObject | Kind::EndArray) => self.open = self.open.saturating_sub(1),
            _ => {}
        }
        let next = self.pos.map_or(0, |p| p.saturating_add(1));
        self.pos = Some(next.min(self.rec.tokens.len()));
        self.current_token()
    }

    /// What the request lends this parse, if anything.
    pub fn host(&self) -> Option<Host<'r>> {
        self.host
    }

    /// `currentToken()`.
    pub fn current_token(&self) -> Option<Kind> {
        self.current().map(|t| t.kind)
    }

    /// The current token's text: a key's name, a string's value, a number
    /// as written, `true` or `false`; empty for structure and null.
    pub fn text(&self) -> &'r str {
        self.current()
            .and_then(|t| {
                self.rec
                    .text
                    .get(usize::try_from(t.start).ok()?..usize::try_from(t.end).ok()?)
            })
            .unwrap_or("")
    }

    /// `currentName()`: on a field name its name; on a value, the name of
    /// the field it is the value of (`None` in an array or at the root).
    pub fn current_name(&self) -> Option<&'r str> {
        let pos = self.pos?;
        let kind = self.tok(pos)?.kind;
        if kind == Kind::FieldName {
            return Some(self.text());
        }
        if matches!(kind, Kind::EndObject | Kind::EndArray) {
            return None;
        }
        let prev = pos.checked_sub(1)?;
        let before = self.tok(prev)?;
        (before.kind == Kind::FieldName).then(|| {
            self.rec
                .text
                .get(before.start as usize..before.end as usize)
                .unwrap_or("")
        })
    }

    /// How many more bytes the recording the parser reads may take: what a
    /// body decoded from it may record, so that all of a request's
    /// recordings stay within the first one's limit.
    pub fn remaining(&self) -> usize {
        self.rec.remaining()
    }

    /// How many containers enclose the current token, counting those of
    /// the bodies this recording was decoded from; a start token counts
    /// itself, an end token does not.
    pub fn depth(&self) -> usize {
        let local = match self.current_token() {
            Some(Kind::StartObject | Kind::StartArray) => self.open.saturating_add(1),
            Some(Kind::EndObject | Kind::EndArray) => self.open.saturating_sub(1),
            _ => self.open,
        };
        self.rec.depth_base.saturating_add(local)
    }

    /// `getTokenLocation()`: where the current token starts.
    pub fn location(&self) -> Location {
        self.current()
            .map_or(Location { line: 1, column: 1 }, |t| Location {
                line: u64::from(t.line),
                column: u64::from(t.column),
            })
    }

    /// `skipChildren()`: on a start token, moves to its matching end; on
    /// anything else, stays.
    pub fn skip_children(&mut self) {
        if !matches!(
            self.current_token(),
            Some(Kind::StartObject | Kind::StartArray)
        ) {
            return;
        }
        let mut depth = 0usize;
        while let Some(kind) = self.current_token() {
            match kind {
                Kind::StartObject | Kind::StartArray => depth = depth.saturating_add(1),
                Kind::EndObject | Kind::EndArray => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        return;
                    }
                }
                _ => {}
            }
            self.next_token();
        }
    }
}

#[cfg(test)]
#[path = "tokens_tests.rs"]
mod tests;
