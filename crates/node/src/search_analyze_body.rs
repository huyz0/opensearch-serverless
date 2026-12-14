//! The body of an `_analyze` request: its text, analyzer, field, normalizer and
//! inline components.

use oss_doc::lucene::custom::{Component, MAX_INLINE};
use oss_reader::dsl::tokens::Kind;
use oss_rest::RestError;

use super::not_supported;

/// The most parameters an inline component may carry, and values of one.
const MAX_INLINE_PARAMS: usize = 32;
const MAX_INLINE_VALUES: usize = 1_024;

/// What `_analyze` asked for.
pub(super) struct Asked<'r> {
    pub(super) texts: Vec<&'r str>,
    pub(super) analyzer: Option<&'r str>,
    pub(super) field: Option<&'r str>,
    pub(super) normalizer: Option<&'r str>,
    pub(super) tokenizer: Option<Component>,
    pub(super) char_filters: Vec<Component>,
    pub(super) filters: Vec<Component>,
    pub(super) explain: bool,
    /// The attributes `explain` shows, lower-cased; all when none.
    pub(super) attributes: Vec<String>,
}

/// The parameters of an inline component's object, read as settings carry
/// them: scalars as their text, arrays as their elements.
fn definition(p: &mut oss_reader::dsl::tokens::Parser<'_>) -> Result<Component, RestError> {
    let wrong = || RestError::illegal_argument("an inline component has a value of the wrong type");
    let mut params: Vec<(String, Vec<String>)> = Vec::new();
    while p.next_token() == Some(Kind::FieldName) {
        if params.len() >= MAX_INLINE_PARAMS {
            return Err(RestError::illegal_argument(
                "an inline component has too many parameters",
            ));
        }
        let key = p.text().to_owned();
        let values = match p.next_token() {
            Some(Kind::String | Kind::Number | Kind::Bool) => vec![p.text().to_owned()],
            Some(Kind::StartArray) => {
                let mut values = Vec::new();
                loop {
                    match p.next_token() {
                        Some(Kind::String | Kind::Number | Kind::Bool) => {
                            if values.len() >= MAX_INLINE_VALUES {
                                return Err(RestError::illegal_argument(
                                    "an inline parameter lists too many values",
                                ));
                            }
                            values.push(p.text().to_owned());
                        }
                        Some(Kind::EndArray) => break,
                        _ => return Err(wrong()),
                    }
                }
                values
            }
            _ => return Err(wrong()),
        };
        params.push((key, values));
    }
    Ok(Component::Definition(params))
}

/// The components of a `filter` or `char_filter` array.
fn components(p: &mut oss_reader::dsl::tokens::Parser<'_>) -> Result<Vec<Component>, RestError> {
    let mut out = Vec::new();
    loop {
        let next = p.next_token();
        if next != Some(Kind::EndArray) && out.len() >= MAX_INLINE {
            return Err(RestError::illegal_argument("too many inline components"));
        }
        match next {
            Some(Kind::String) => out.push(Component::Name(p.text().to_owned())),
            Some(Kind::StartObject) => out.push(definition(p)?),
            Some(Kind::EndArray) => return Ok(out),
            _ => {
                return Err(RestError::illegal_argument(
                    "a filter must be a name or an object",
                ));
            }
        }
    }
}

pub(super) fn asked(rec: &oss_reader::dsl::Recorder) -> Result<Asked<'_>, RestError> {
    let mut asked = Asked {
        texts: Vec::new(),
        analyzer: None,
        field: None,
        normalizer: None,
        tokenizer: None,
        char_filters: Vec::new(),
        filters: Vec::new(),
        explain: false,
        attributes: Vec::new(),
    };
    if rec.is_empty() {
        return Ok(asked);
    }
    let mut p = rec.parser();
    if p.next_token() != Some(Kind::StartObject) {
        return Err(RestError::illegal_argument(
            "an _analyze body must be a JSON object",
        ));
    }
    while p.next_token() == Some(Kind::FieldName) {
        let key = p.text();
        match (key, p.next_token()) {
            ("text", Some(Kind::String)) => asked.texts.push(p.text()),
            ("text", Some(Kind::StartArray)) => {
                while let Some(kind) = p.next_token() {
                    match kind {
                        Kind::String => asked.texts.push(p.text()),
                        Kind::EndArray => break,
                        _ => {
                            return Err(RestError::illegal_argument(
                                "[text] must be a string or an array of strings",
                            ));
                        }
                    }
                }
            }
            ("analyzer", Some(Kind::String)) => asked.analyzer = Some(p.text()),
            ("field", Some(Kind::String)) => asked.field = Some(p.text()),
            ("normalizer", Some(Kind::String)) => asked.normalizer = Some(p.text()),
            ("explain", Some(Kind::Bool)) => asked.explain = p.text() == "true",
            ("attributes", Some(Kind::StartArray)) => {
                while let Some(kind) = p.next_token() {
                    match kind {
                        // ALLOC: one name an attribute the request lists, inside its body.
                        Kind::String => asked.attributes.push(p.text().to_lowercase()),
                        Kind::EndArray => break,
                        _ => {
                            return Err(RestError::illegal_argument(
                                "[attributes] must be an array of strings",
                            ));
                        }
                    }
                }
            }
            ("tokenizer", Some(Kind::String)) => {
                asked.tokenizer = Some(Component::Name(p.text().to_owned()));
            }
            ("tokenizer", Some(Kind::StartObject)) => asked.tokenizer = Some(definition(&mut p)?),
            ("filter", Some(Kind::StartArray)) => asked.filters = components(&mut p)?,
            ("char_filter", Some(Kind::StartArray)) => asked.char_filters = components(&mut p)?,
            (
                "text" | "analyzer" | "field" | "normalizer" | "tokenizer" | "filter"
                | "char_filter" | "explain" | "attributes",
                _,
            ) => {
                return Err(RestError::illegal_argument(format!(
                    "[{key}] has the wrong type"
                )));
            }
            (other, _) => {
                return Err(not_supported(&format!("the _analyze key [{other}]")));
            }
        }
    }
    Ok(asked)
}
