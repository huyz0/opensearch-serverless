//! Reads just the visibility setting from an index descriptor.

use oss_rest::RestError;
use oss_rest::json::{Limits, Token, TokenSink, Tokenizer};

/// Allocation bound for the visibility tokenizer and its capped buffers.
pub(super) fn scratch_bytes(settings: &[u8]) -> usize {
    (32usize << 10).saturating_add(settings.len().clamp(1, 50_000).saturating_mul(4))
}

/// Reads the flat or object-shaped hidden setting without materializing the
/// rest of the descriptor settings.
pub(super) fn hidden(settings: &[u8]) -> Result<bool, RestError> {
    // ALLOC: one tokenizer bounded by the already reserved descriptor buffer.
    let mut tokenizer = Tokenizer::new(Limits {
        max_depth: 64,
        max_key_bytes: settings.len().clamp(1, 50_000),
        ..Limits::default()
    });
    let mut visibility = Visibility::default();
    tokenizer.feed(settings, &mut visibility)?;
    tokenizer.finish(&mut visibility)?;
    Ok(visibility.flat.or(visibility.nested).unwrap_or(false))
}

#[derive(Clone, Copy, Default)]
enum Field {
    #[default]
    Other,
    Flat,
    Index,
    Nested,
}

#[derive(Default)]
struct Visibility {
    depth: usize,
    in_index: bool,
    field: Field,
    flat: Option<bool>,
    nested: Option<bool>,
}

impl Visibility {
    fn setting(&mut self, value: bool) -> Result<(), RestError> {
        let slot = match std::mem::take(&mut self.field) {
            Field::Flat => &mut self.flat,
            Field::Nested => &mut self.nested,
            Field::Other | Field::Index => return Ok(()),
        };
        if slot.replace(value).is_some() {
            return Err(RestError::json_parse("duplicate index.hidden setting"));
        }
        Ok(())
    }
}

impl TokenSink for Visibility {
    type Error = RestError;

    fn token(&mut self, token: Token<'_>) -> Result<(), RestError> {
        match token {
            Token::Key(key) => {
                self.field = match (self.depth, self.in_index, key) {
                    (1, _, "index.hidden") => Field::Flat,
                    (1, _, "index") => Field::Index,
                    (2, true, "hidden") => Field::Nested,
                    _ => Field::Other,
                };
            }
            Token::StartObject | Token::StartArray => {
                if self.depth == 1
                    && matches!(self.field, Field::Index)
                    && token == Token::StartObject
                {
                    self.in_index = true;
                }
                self.setting(false)?;
                self.depth = self.depth.saturating_add(1);
            }
            Token::EndObject | Token::EndArray => {
                if self.depth == 2 {
                    self.in_index = false;
                }
                self.depth = self.depth.saturating_sub(1);
            }
            Token::Str { text, last } => self.setting(last && text == "true")?,
            Token::Bool(value) => self.setting(value)?,
            Token::Number(_) | Token::Null => self.setting(false)?,
        }
        Ok(())
    }
}
