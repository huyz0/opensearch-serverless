//! Parses the recorded body of a Search or Count request.

use super::{SearchSource, unknown_key};
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser, Recorder};

impl SearchSource {
    /// `SearchSourceBuilder.parseXContent(parser, true)` over a recorded
    /// body; an empty body is the default source. A `wrapper` query and a
    /// `terms` lookup are refused: nothing would charge or read for them.
    pub fn parse(rec: &Recorder) -> Result<Self, DslError> {
        let source = Self::parse_from(rec, rec.parser(), false)?;
        // A profile is answered only where the search handler writes it
        // ([`SearchSource::parse_hosted`]); every other reader of a body
        // refuses it rather than answer without one.
        if source.profile {
            return Err(super::unsupported("profile"));
        }
        Ok(source)
    }

    /// [`SearchSource::parse`], leaning on `host` for the memory a
    /// `wrapper` query decodes into and the documents a `terms` lookup
    /// reads.
    pub fn parse_hosted<'r>(
        rec: &'r Recorder,
        host: &'r std::cell::RefCell<dyn crate::dsl::tokens::ParseHost + 'r>,
    ) -> Result<Self, DslError> {
        crate::dsl::queries::terms_lookup::parse_hosted(rec, host, false)
    }

    /// Reads a Count body, whose only top-level field is `query`.
    /// Uses the same host-backed query parser as a search.
    ///
    /// # Errors
    ///
    /// The same query and host errors as [`Self::parse_hosted`], or a
    /// parsing error at an unexpected Count body field.
    pub fn parse_count_hosted<'r>(
        rec: &'r Recorder,
        host: &'r std::cell::RefCell<dyn crate::dsl::tokens::ParseHost + 'r>,
    ) -> Result<Self, DslError> {
        crate::dsl::queries::terms_lookup::parse_hosted(rec, host, true)
    }

    pub(crate) fn parse_from<'r>(
        rec: &'r Recorder,
        mut p: Parser<'r>,
        query_only: bool,
    ) -> Result<Self, DslError> {
        let mut source = SearchSource::default();
        if rec.is_empty() {
            return Ok(source);
        }
        let token = p.next_token();
        if token != Some(Kind::StartObject) {
            return Err(DslError::parsing(
                p.location(),
                // ALLOC: error path; one message.
                format!(
                    "Expected [START_OBJECT] but found [{}]",
                    token.map_or("null", Kind::name)
                ),
            ));
        }
        let mut name = "";
        while let Some(token) = p.next_token() {
            match token {
                Kind::EndObject => break,
                Kind::FieldName => {
                    name = p.text();
                    if query_only && name != "query" {
                        // ALLOC: one parsing diagnostic for a bounded field name.
                        return Err(DslError::parsing(
                            p.location(),
                            format!("request does not support [{name}]"),
                        ));
                    }
                }
                k if k.is_value() => source.value(&p, name, k)?,
                Kind::StartObject => source.object(&mut p, name)?,
                Kind::StartArray => source.array(&mut p, name)?,
                k => return Err(unknown_key(&p, k, name)),
            }
        }
        // The tokenizer refuses anything after the root value, so nothing
        // follows the main object here.
        source.apply_stored_fields()?;
        if let Some(slice) = &source.slice {
            source.query = Some(slice.narrow(source.query.take()));
        }
        Ok(source)
    }
}
