//! The `phrase` suggestion of the search body's `suggest`:
//! `PhraseSuggestionBuilder.fromXContent` with its setters' checks,
//! `DirectCandidateGeneratorBuilder`'s parser and `SmoothingModel.fromXContent`
//! (server/src/main/java/org/opensearch/search/suggest/phrase/) at
//! OpenSearch 3.10.0. What stock accepts and this node does not serve (a
//! `collate`, `linear_interpolation`, a generator's filters) is refused by
//! name.

use crate::dsl::error::DslError;
use crate::dsl::suggest::{Options, TermSpec, illegal, option, positive};
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, float_value, int_value};

/// `StupidBackoff.DEFAULT_BACKOFF_DISCOUNT`.
const DEFAULT_DISCOUNT: f64 = 0.4;

/// `Laplace.DEFAULT_LAPLACE_ALPHA`.
const DEFAULT_ALPHA: f64 = 0.5;

/// The smoothing model that scores a word by its n-grams' counts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Smoothing {
    /// `PhraseSuggestionContext.DEFAULT_SCORER`: stupid backoff at the
    /// float `0.4f`, widened to a double as stock's lambda does.
    Default,
    /// `stupid_backoff`, with its discount.
    StupidBackoff(f64),
    /// `laplace`, with its alpha.
    Laplace(f64),
}

/// One `phrase` suggestion, checked, with stock's defaults.
#[derive(Clone, Debug, PartialEq)]
pub struct PhraseSpec {
    /// The name its answer is written under.
    pub name: String,
    /// The text, its own or the global one.
    pub text: String,
    /// The field whose terms and n-grams score the corrections.
    pub field: String,
    /// `analyzer`, when given.
    pub analyzer: Option<String>,
    /// The options kept: 5 by default.
    pub size: usize,
    /// The corrections a shard keeps: `size`, at least 5, by default.
    pub shard_size: usize,
    /// `gram_size`: 1 by default (no analyzer here makes shingles).
    pub gram_size: usize,
    /// `real_word_error_likelihood`: 0.95 by default.
    pub real_word_error_likelihood: f32,
    /// `confidence`: 1.0 by default.
    pub confidence: f32,
    /// `max_errors`: 0.5 by default.
    pub max_errors: f32,
    /// `separator`: a space by default.
    pub separator: String,
    /// `force_unigrams`: true by default.
    pub force_unigrams: bool,
    /// `token_limit`: 10 by default.
    pub token_limit: usize,
    /// The candidate generators, each a [`TermSpec`] without a name or a
    /// text; empty for the one stock makes on the field.
    pub generators: Vec<TermSpec>,
    /// `smoothing`.
    pub smoothing: Smoothing,
    /// `highlight`'s `pre_tag` and `post_tag`, when given.
    pub highlight: Option<(String, String)>,
}

/// A `phrase` object as read, before the text is settled.
pub(super) struct PhraseOptions {
    spec: PhraseSpec,
    shard_size: Option<usize>,
    size: Option<usize>,
}

impl PhraseOptions {
    /// The spec, with `name` and `text`, and the sizes settled as
    /// `SuggestionBuilder.populateCommonFields` does.
    pub(super) fn into_spec(self, name: String, text: String) -> PhraseSpec {
        let size = self.size.unwrap_or(5);
        PhraseSpec {
            name,
            text,
            size,
            shard_size: self.shard_size.unwrap_or(size.max(5)),
            ..self.spec
        }
    }
}

fn no_support(p: &Parser<'_>, name: &str) -> DslError {
    DslError::parsing(
        p.location(),
        // ALLOC: error path; one message.
        format!("suggester[phrase] doesn't support field [{name}]"),
    )
}

fn double(p: &Parser<'_>) -> Result<f64, DslError> {
    match p.current_token() {
        Some(Kind::Number | Kind::String) => p.text().trim().parse::<f64>().map_err(|_| {
            // ALLOC: error path; one message.
            illegal(&format!("For input string: \"{}\"", p.text()))
        }),
        _ => Err(illegal("a number is expected")),
    }
}

/// One generator object, the parser on its start.
fn generator(p: &mut Parser<'_>) -> Result<TermSpec, DslError> {
    let mut o = Options::default();
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(k) if k.is_value() && k != Kind::Null => match current {
                "pre_filter" | "post_filter" => {
                    // ALLOC: error path; one message.
                    return Err(DslError::unsupported(&format!(
                        "a direct generator's [{current}]"
                    )));
                }
                "field" | "size" | "suggest_mode" | "accuracy" | "sort" | "string_distance"
                | "max_edits" | "max_inspections" | "max_term_freq" | "prefix_length"
                | "min_word_length" | "min_doc_freq" => option(p, current, &mut o)?,
                _ => {
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!("[direct_generator] unknown field [{current}]"),
                    ));
                }
            },
            Some(_) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("[direct_generator] failed to parse field [{current}]"),
                ));
            }
        }
    }
    let Some(field) = o.field.clone() else {
        return Err(DslError::parsing(
            p.location(),
            "[direct_generator] failed to parse field [field]: the required field option [field] is missing",
        ));
    };
    if field.is_empty() {
        return Err(illegal("generator field name is empty"));
    }
    let size = o.size.unwrap_or(5);
    Ok(generator_spec(field, size, &o))
}

/// A generator as a [`TermSpec`]: its own options, no text.
pub(super) fn generator_spec(field: String, size: usize, o: &Options) -> TermSpec {
    TermSpec {
        // ALLOC: empty, no allocation.
        name: String::new(),
        // ALLOC: empty, no allocation.
        text: String::new(),
        field,
        analyzer: None,
        size,
        shard_size: size,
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
    }
}

/// The generator stock makes for a phrase with none: the field, and the
/// term suggester's defaults.
pub(crate) fn default_generator(field: &str) -> TermSpec {
    // ALLOC: one field name.
    generator_spec(field.to_owned(), 5, &Options::default())
}

/// The `smoothing` object, the parser on its start.
fn smoothing(p: &mut Parser<'_>) -> Result<Smoothing, DslError> {
    let mut model = Smoothing::Default;
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(Kind::StartObject) => {
                let mut value = None;
                let mut inner = "";
                loop {
                    match p.next_token() {
                        Some(Kind::EndObject) | None => break,
                        Some(Kind::FieldName) => inner = p.text(),
                        Some(k) if k.is_value() => {
                            let wanted = if current == "stupid_backoff" {
                                "discount"
                            } else {
                                "alpha"
                            };
                            if k != Kind::Null
                                && inner == wanted
                                && current != "linear_interpolation"
                            {
                                value = Some(double(p)?);
                            }
                        }
                        Some(Kind::StartObject | Kind::StartArray) => p.skip_children(),
                        Some(_) => {}
                    }
                }
                model = match current {
                    "stupid_backoff" => Smoothing::StupidBackoff(value.unwrap_or(DEFAULT_DISCOUNT)),
                    "laplace" => Smoothing::Laplace(value.unwrap_or(DEFAULT_ALPHA)),
                    "linear_interpolation" => {
                        return Err(DslError::unsupported(
                            "the [linear_interpolation] smoothing",
                        ));
                    }
                    _ => {
                        // ALLOC: error path; one message.
                        return Err(illegal(&format!(
                            // ALLOC: error path; one message.
                            "suggester[phrase] doesn't support object field [{current}]"
                        )));
                    }
                };
            }
            Some(k) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("[smoothing] unknown token [{}] after [{current}]", k.name()),
                ));
            }
        }
    }
    Ok(model)
}

/// The `highlight` object, the parser on its start: `PhraseSuggestionBuilder`
/// reads the two tags, and `highlight(pre, post)` needs both.
fn highlight(p: &mut Parser<'_>) -> Result<Option<(String, String)>, DslError> {
    let (mut pre, mut post) = (None, None);
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(k) if k.is_value() => match current {
                // ALLOC: one tag, bounded by the body's recording.
                "pre_tag" => pre = Some(p.text().to_owned()),
                // ALLOC: as above.
                "post_tag" => post = Some(p.text().to_owned()),
                _ => {
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!("suggester[phrase][highlight] doesn't support field [{current}]"),
                    ));
                }
            },
            Some(_) => {}
        }
    }
    match (pre, post) {
        (Some(pre), Some(post)) => Ok(Some((pre, post))),
        (None, None) => Ok(None),
        _ => Err(illegal(
            "Pre and post tag must both be null or both not be null.",
        )),
    }
}

/// The `phrase` object, the parser on its start.
pub(super) fn phrase(p: &mut Parser<'_>) -> Result<PhraseOptions, DslError> {
    let mut spec = PhraseSpec {
        // ALLOC: empty, no allocation.
        name: String::new(),
        // ALLOC: empty, no allocation.
        text: String::new(),
        // ALLOC: empty, no allocation.
        field: String::new(),
        analyzer: None,
        size: 5,
        shard_size: 5,
        gram_size: 1,
        real_word_error_likelihood: 0.95,
        confidence: 1.0,
        max_errors: 0.5,
        // ALLOC: one separator.
        separator: " ".to_owned(),
        force_unigrams: true,
        token_limit: 10,
        // ALLOC: empty, no allocation.
        generators: Vec::new(),
        smoothing: Smoothing::Default,
        highlight: None,
    };
    let (mut size, mut shard_size) = (None, None);
    let mut field = None;
    // ALLOC: one field name, bounded by the body.
    let mut current = String::new();
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            // ALLOC: one name, bounded by the body's recording.
            Some(Kind::FieldName) => current = p.text().to_owned(),
            Some(Kind::Null) => return Err(no_support(p, &current)),
            Some(k) if k.is_value() => match current.as_str() {
                // ALLOC: one name, bounded by the body's recording.
                "analyzer" => spec.analyzer = Some(p.text().to_owned()),
                // ALLOC: as above.
                "field" => field = Some(p.text().to_owned()),
                "size" => size = Some(positive(p, "size")?),
                "shard_size" => shard_size = Some(positive(p, "shardSize")?),
                "real_word_error_likelihood" => {
                    let v = float_value(p)?;
                    if v <= 0.0 {
                        return Err(illegal("real_word_error_likelihood must be > 0.0"));
                    }
                    spec.real_word_error_likelihood = v;
                }
                "confidence" => {
                    let v = float_value(p)?;
                    if v < 0.0 {
                        return Err(illegal("confidence must be >= 0.0"));
                    }
                    spec.confidence = v;
                }
                // ALLOC: one separator, bounded by the body's recording.
                "separator" => spec.separator = p.text().to_owned(),
                "max_errors" => {
                    let v = float_value(p)?;
                    if v <= 0.0 {
                        return Err(illegal("max_error must be > 0.0"));
                    }
                    spec.max_errors = v;
                }
                "gram_size" => {
                    let v = int_value(p)?;
                    if v < 1 {
                        return Err(illegal("gramSize must be >= 1"));
                    }
                    spec.gram_size = usize::try_from(v).unwrap_or(usize::MAX);
                }
                "force_unigrams" => spec.force_unigrams = bool_value(p)?,
                "token_limit" => {
                    let v = int_value(p)?;
                    if v < 1 {
                        return Err(illegal("token_limit must be >= 1"));
                    }
                    spec.token_limit = usize::try_from(v).unwrap_or(usize::MAX);
                }
                other => return Err(no_support(p, other)),
            },
            Some(Kind::StartArray) if current == "direct_generator" => {
                while let Some(Kind::StartObject) = p.next_token() {
                    spec.generators.push(generator(p)?);
                }
            }
            Some(Kind::StartArray) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("suggester[phrase]  doesn't support array field [{current}]"),
                ));
            }
            Some(Kind::StartObject) => match current.as_str() {
                "smoothing" => spec.smoothing = smoothing(p)?,
                "highlight" => spec.highlight = highlight(p)?,
                "collate" => return Err(DslError::unsupported("a phrase suggestion's [collate]")),
                _ => {
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!("suggester[phrase]  doesn't support array field [{current}]"),
                    ));
                }
            },
            Some(_) => return Err(no_support(p, &current)),
        }
    }
    let Some(field) = field else {
        return Err(DslError::Failure(crate::failure::Failure::opensearch(
            "parse_exception",
            "the required field option [field] is missing",
        )));
    };
    if field.is_empty() {
        return Err(illegal("suggestion field name is empty"));
    }
    spec.field = field;
    Ok(PhraseOptions {
        spec,
        shard_size,
        size,
    })
}

#[cfg(test)]
#[path = "suggest_phrase_tests.rs"]
mod tests;
