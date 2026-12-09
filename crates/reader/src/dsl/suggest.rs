//! The search body's `suggest`: `SuggestBuilder.fromXContent`,
//! `SuggestionBuilder.fromXContent` and `TermSuggestionBuilder.fromXContent`
//! with its setters' checks
//! (server/src/main/java/org/opensearch/search/suggest/) at OpenSearch
//! 3.10.0. The `term` and `phrase` suggesters are served (the phrase
//! options are read by [`super::suggest_phrase`]); `completion` is refused
//! as not served yet, and so are a `prefix` or `regex`, which only a
//! completion reads.

use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{float_value, int_value};

/// `SortBy`: how a term's options are ordered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SortBy {
    /// The best score first, then the most frequent, then the term.
    Score,
    /// The most frequent first, then the best score, then the term.
    Frequency,
}

/// `TermSuggestionBuilder.SuggestMode`: which terms get suggestions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Only a term the shard lacks.
    Missing,
    /// Only terms more frequent than the text's term.
    Popular,
    /// Every term.
    Always,
}

/// `TermSuggestionBuilder.StringDistanceImpl`: how a candidate is scored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Distance {
    /// The edit distance the candidates were found by.
    Internal,
    /// `LuceneLevenshteinDistance`.
    DamerauLevenshtein,
    /// `LevenshteinDistance`.
    Levenshtein,
    /// `NGramDistance`.
    Ngram,
    /// `JaroWinklerDistance`.
    JaroWinkler,
}

/// One `term` suggestion, checked, with stock's defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct TermSpec {
    /// The name its answer is written under.
    pub name: String,
    /// The text, its own or the global one.
    pub text: String,
    /// The field whose terms are suggested.
    pub field: String,
    /// `analyzer`, when given.
    pub analyzer: Option<String>,
    /// The options kept for each term: 5 by default.
    pub size: usize,
    /// The options a shard keeps for each term: `size`, at least 5, by default.
    pub shard_size: usize,
    /// `sort`.
    pub sort: SortBy,
    /// `suggest_mode`.
    pub mode: Mode,
    /// `accuracy`: 0.5 by default.
    pub accuracy: f32,
    /// `string_distance`.
    pub distance: Distance,
    /// `max_edits`: 2 by default.
    pub max_edits: i32,
    /// `max_inspections`: 5 by default.
    pub max_inspections: i32,
    /// `max_term_freq`: 0.01 by default.
    pub max_term_freq: f32,
    /// `prefix_length`: 1 by default.
    pub prefix_length: i32,
    /// `min_word_length`: 4 by default.
    pub min_word_length: i32,
    /// `min_doc_freq`: 0 by default.
    pub min_doc_freq: f32,
}

pub(super) fn illegal(reason: &str) -> DslError {
    DslError::illegal(reason)
}

/// One `suggest` object, checked: its `term` and `phrase` suggestions, each
/// in request order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Suggest {
    /// The `term` suggestions.
    pub terms: Vec<TermSpec>,
    /// The `phrase` suggestions.
    pub phrases: Vec<super::suggest_phrase::PhraseSpec>,
}

/// The suggester's options as read, before the text and the shard size are settled.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Options {
    pub(super) field: Option<String>,
    pub(super) analyzer: Option<String>,
    pub(super) size: Option<usize>,
    pub(super) shard_size: Option<usize>,
    pub(super) sort: SortBy,
    pub(super) mode: Mode,
    pub(super) accuracy: f32,
    pub(super) distance: Distance,
    pub(super) max_edits: i32,
    pub(super) max_inspections: i32,
    pub(super) max_term_freq: f32,
    pub(super) prefix_length: i32,
    pub(super) min_word_length: i32,
    pub(super) min_doc_freq: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            field: None,
            analyzer: None,
            size: None,
            shard_size: None,
            sort: SortBy::Score,
            mode: Mode::Missing,
            accuracy: 0.5,
            distance: Distance::Internal,
            max_edits: 2,
            max_inspections: 5,
            max_term_freq: 0.01,
            prefix_length: 1,
            min_word_length: 4,
            min_doc_freq: 0.0,
        }
    }
}

/// `SuggestionBuilder.size` and `shardSize`: a count above 0.
pub(super) fn positive(p: &Parser<'_>, what: &str) -> Result<usize, DslError> {
    let n = int_value(p)?;
    if n <= 0 {
        // ALLOC: error path; one message.
        return Err(illegal(&format!("{what} must be positive")));
    }
    Ok(usize::try_from(n).unwrap_or(usize::MAX))
}

/// `Enum.valueOf`'s refusal of a name that is no constant.
pub(super) fn no_constant(class: &str, text: &str) -> DslError {
    // ALLOC: error path; one message.
    illegal(&format!(
        "No enum constant org.opensearch.search.suggest.{class}.{}",
        text.to_uppercase()
    ))
}

/// A frequency, as `maxTermFreq` and `minDocFreq` check it: not negative,
/// and whole above 1.
pub(super) fn frequency(value: f32, name: &str) -> Result<f32, DslError> {
    if value < 0.0 {
        // ALLOC: error path; one message.
        return Err(illegal(&format!("{name} must be positive")));
    }
    if value > 1.0 && value.fract() != 0.0 {
        // ALLOC: error path; one message.
        return Err(illegal(&format!(
            "if {name} is greater than 1, it must not be a fraction"
        )));
    }
    Ok(value)
}

/// One value of the `term` object into `o`.
pub(super) fn option(p: &Parser<'_>, name: &str, o: &mut Options) -> Result<(), DslError> {
    match name {
        // ALLOC: one name, bounded by the body's recording.
        "analyzer" => o.analyzer = Some(p.text().to_owned()),
        // ALLOC: as above.
        "field" => o.field = Some(p.text().to_owned()),
        "size" => o.size = Some(positive(p, "size")?),
        "shard_size" => o.shard_size = Some(positive(p, "shardSize")?),
        "suggest_mode" => {
            o.mode = match p.text().to_uppercase().as_str() {
                "MISSING" => Mode::Missing,
                "POPULAR" => Mode::Popular,
                "ALWAYS" => Mode::Always,
                _ => {
                    return Err(no_constant(
                        "term.TermSuggestionBuilder.SuggestMode",
                        p.text(),
                    ));
                }
            };
        }
        "accuracy" => {
            let v = float_value(p)?;
            if !(0.0..=1.0).contains(&v) {
                return Err(illegal("accuracy must be between 0 and 1"));
            }
            o.accuracy = v;
        }
        "sort" => {
            o.sort = match p.text().to_uppercase().as_str() {
                "SCORE" => SortBy::Score,
                "FREQUENCY" => SortBy::Frequency,
                _ => return Err(no_constant("SortBy", p.text())),
            };
        }
        "string_distance" => {
            o.distance = match p.text().to_lowercase().as_str() {
                "internal" => Distance::Internal,
                "damerau_levenshtein" => Distance::DamerauLevenshtein,
                "levenshtein" => Distance::Levenshtein,
                "ngram" => Distance::Ngram,
                "jaro_winkler" => Distance::JaroWinkler,
                // ALLOC: error path; one message.
                _ => return Err(illegal(&format!("Illegal distance option {}", p.text()))),
            };
        }
        "max_edits" => {
            let v = int_value(p)?;
            if !(1..=2).contains(&v) {
                return Err(illegal("maxEdits must be between 1 and 2"));
            }
            o.max_edits = v;
        }
        "max_inspections" => {
            let v = int_value(p)?;
            if v < 0 {
                return Err(illegal("maxInspections must be positive"));
            }
            o.max_inspections = v;
        }
        "max_term_freq" => {
            o.max_term_freq = frequency(float_value(p)?, "maxTermFreq")?;
        }
        "prefix_length" => {
            let v = int_value(p)?;
            if v < 0 {
                return Err(illegal("prefixLength must be positive"));
            }
            if v == 0 {
                // A prefix of 0 walks the shard's whole terms dictionary.
                return Err(DslError::unsupported("a suggestion's [prefix_length] of 0"));
            }
            o.prefix_length = v;
        }
        "min_word_length" => {
            let v = int_value(p)?;
            if v < 1 {
                return Err(illegal("minWordLength must be greater or equal to 1"));
            }
            o.min_word_length = v;
        }
        "min_doc_freq" => {
            o.min_doc_freq = frequency(float_value(p)?, "minDocFreq")?;
        }
        _ => {
            return Err(DslError::parsing(
                p.location(),
                // ALLOC: error path; one message.
                format!("suggester[term] doesn't support field [{name}]"),
            ));
        }
    }
    Ok(())
}

/// The `term` object, the parser on its start.
fn term(p: &mut Parser<'_>) -> Result<Options, DslError> {
    let mut o = Options::default();
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(k) if k.is_value() && k != Kind::Null => option(p, current, &mut o)?,
            Some(_) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("suggester[term] parsing failed on [{current}]"),
                ));
            }
        }
    }
    match o.field.as_deref() {
        None => Err(DslError::Failure(crate::failure::Failure::opensearch(
            "parse_exception",
            "the required field option [field] is missing",
        ))),
        Some("") => Err(illegal("suggestion field name is empty")),
        Some(_) => Ok(o),
    }
}

/// What one suggestion's object holds.
enum Parsed {
    Term(Options),
    Phrase(super::suggest_phrase::PhraseOptions),
}

/// One named suggestion's object, the parser on its start: its text, and
/// the suggester's options.
fn suggestion(p: &mut Parser<'_>) -> Result<(Option<String>, Parsed), DslError> {
    let mut text = None;
    let mut options = None;
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            // `Token.isValue()` is false for a null, which is read past.
            Some(Kind::Null) => {}
            // ALLOC: one text, bounded by the body's recording.
            Some(k) if k.is_value() && current == "text" => text = Some(p.text().to_owned()),
            Some(k) if k.is_value() && matches!(current, "prefix" | "regex") => {
                return Err(DslError::unsupported(
                    // ALLOC: error path; one message.
                    &format!("a suggestion's [{current}]"),
                ));
            }
            Some(k) if k.is_value() => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("suggestion does not support [{current}]"),
                ));
            }
            Some(Kind::StartObject) => match current {
                "term" => options = Some(Parsed::Term(term(p)?)),
                "phrase" => options = Some(Parsed::Phrase(super::suggest_phrase::phrase(p)?)),
                "completion" => {
                    return Err(DslError::unsupported(
                        // ALLOC: error path; one message.
                        &format!("the [{current}] suggester"),
                    ));
                }
                unknown => {
                    let at = p.location();
                    return Err(DslError::Failure(crate::failure::Failure::plain(
                        "named_object_not_found_exception",
                        // ALLOC: error path; one message.
                        format!("[{}:{}] unknown field [{unknown}]", at.line, at.column),
                    )));
                }
            },
            // `SuggestionBuilder.fromXContent` reads past an array's tokens.
            Some(_) => {}
        }
    }
    let Some(options) = options else {
        return Err(DslError::Failure(crate::failure::Failure::opensearch(
            "parse_exception",
            "missing suggestion object",
        )));
    };
    Ok((text, options))
}

/// The `suggest` object, the parser on its start: each named `term`
/// suggestion, in order, with the global `text` where it has none.
///
/// # Errors
///
/// A [`DslError`] for what stock refuses, and for what is not served.
pub fn parse(p: &mut Parser<'_>) -> Result<Suggest, DslError> {
    let mut global = None;
    // ALLOC: one entry a suggestion, bounded by the body's recording.
    let mut read: Vec<(String, Option<String>, Parsed)> = Vec::new();
    let mut current: Option<&str> = None;
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = Some(p.text()),
            Some(k) if k.is_value() && k != Kind::Null => {
                if current == Some("text") {
                    // ALLOC: one text, bounded by the body's recording.
                    global = Some(p.text().to_owned());
                } else {
                    // ALLOC: error path; one message.
                    return Err(illegal(&format!(
                        "[suggest] does not support [{}]",
                        current.unwrap_or("null")
                    )));
                }
            }
            Some(Kind::StartObject) => {
                let Some(name) = current else {
                    return Err(illegal("suggestion must have name"));
                };
                let (text, options) = suggestion(p)?;
                if read.iter().any(|(n, _, _)| n == name) {
                    // ALLOC: error path; one message.
                    return Err(illegal(&format!(
                        "already added another suggestion with name [{name}]"
                    )));
                }
                // ALLOC: one name a suggestion, bounded by the body's recording.
                read.push((name.to_owned(), text, options));
            }
            Some(k) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!(
                        "unexpected token [{}] after [{}]",
                        k.name(),
                        current.unwrap_or("null")
                    ),
                ));
            }
        }
    }
    let mut out = Suggest::default();
    for (name, text, parsed) in read {
        let Some(text) = text.or_else(|| global.clone()) else {
            return Err(illegal("The required text option is missing"));
        };
        match parsed {
            Parsed::Term(o) => {
                let size = o.size.unwrap_or(5);
                // ALLOC: one spec a suggestion, bounded by the body's recording.
                out.terms.push(TermSpec {
                    name,
                    text,
                    field: o.field.unwrap_or_default(),
                    analyzer: o.analyzer,
                    size,
                    shard_size: o.shard_size.unwrap_or(size.max(5)),
                    sort: o.sort,
                    mode: o.mode,
                    accuracy: o.accuracy,
                    distance: o.distance,
                    max_edits: o.max_edits,
                    max_inspections: o.max_inspections,
                    max_term_freq: o.max_term_freq,
                    prefix_length: o.prefix_length,
                    min_word_length: o.min_word_length,
                    min_doc_freq: o.min_doc_freq,
                });
            }
            // ALLOC: one spec a suggestion, bounded by the body's recording.
            Parsed::Phrase(o) => out.phrases.push(o.into_spec(name, text)),
        }
    }
    Ok(out)
}

#[cfg(test)]
#[path = "suggest_tests.rs"]
mod tests;
