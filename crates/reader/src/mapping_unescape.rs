//! Decodes the escaped mapping text of a descriptor.

use oss_rest::json::{Location, Token, TokenSink};

use crate::mapping::{MAX_MAPPING_BYTES, MappingError};

/// Collects a JSON string's decoded pieces.
pub(crate) struct Unescape {
    pub(crate) text: String,
}

impl TokenSink for Unescape {
    type Error = MappingError;

    fn token(&mut self, token: Token<'_>) -> Result<(), MappingError> {
        match token {
            Token::Str { text, .. }
                if self.text.len().saturating_add(text.len()) <= MAX_MAPPING_BYTES =>
            {
                self.text.push_str(text);
                Ok(())
            }
            Token::Str { .. } => Err(MappingError("larger than its limit".into())),
            _ => Err(MappingError("not a string".into())),
        }
    }

    fn token_at(&mut self, token: Token<'_>, _: Location) -> Result<(), MappingError> {
        self.token(token)
    }
}
