//! `more_like_this`: documents like the given texts, by the texts' most
//! interesting words.
//!
//! Ported from `MoreLikeThisQueryBuilder.fromXContent`, `#parseLikeField`
//! and `#doToQuery`
//! (server/src/main/java/org/opensearch/index/query/MoreLikeThisQueryBuilder.java)
//! and the like-text half of `MoreLikeThisQuery.rewrite`, `#handleUnlike`
//! and `XMoreLikeThis.addTermFrequencies`
//! (server/src/main/java/org/opensearch/common/lucene/search/), at
//! OpenSearch 3.10.0. The texts are analysed here, when the query is built;
//! which words are interesting depends on the shard's document frequencies,
//! so the engine's `MoreLikeThisSearch` picks them when the searcher
//! rewrites the query. A liked or unliked document (an object in `like` or
//! `unlike`) is refused.

use std::collections::HashMap;

use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use lucene_search::mlt::java_hash_order;
use lucene_search::mlt_search::{MoreLikeThisPart, MoreLikeThisSearch, MoreLikeThisWords};

use super::More;
use crate::dsl::bool_query::MAX_CLAUSES;
use crate::dsl::error::DslError;
use crate::dsl::query::does_not_support;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, float_value, int_value, name_value};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, calculate_min_should_match, match_none};
use crate::mapping::FieldType;

#[path = "more_like_this_words.rs"]
pub(super) mod words;

/// `XMoreLikeThis.DEFAULT_MAX_NUM_TOKENS_PARSED`: the tokens of one like
/// text that count.
pub const MAX_TOKENS_PARSED: usize = 5000;

/// The most like and unlike texts a query takes, and the most distinct
/// words its like texts, or its unlike texts, may hold: OpenSearch takes
/// any number; past these a query is refused rather than held in memory
/// and looked up word by word.
pub const MAX_TEXTS: usize = 1024;
/// See [`MAX_TEXTS`].
pub const MAX_WORDS: usize = 16_384;

/// The refusal of a query past [`MAX_TEXTS`] or [`MAX_WORDS`].
pub(crate) fn too_many(what: &str, limit: usize) -> Failure {
    // ALLOC: error path; one message.
    illegal(format!("[more_like_this] holds more than [{limit}] {what}"))
}

/// A parsed `more_like_this` query.
#[derive(Clone, Debug, PartialEq)]
pub struct MoreLikeThis {
    /// `fields`; none for the index's default fields.
    pub fields: Option<Vec<String>>,
    /// The `like` texts.
    pub like: Vec<String>,
    /// The `unlike` texts, whose words are never kept.
    pub unlike: Vec<String>,
    /// `max_query_terms`.
    pub max_query_terms: i32,
    /// `min_term_freq`.
    pub min_term_freq: i32,
    /// `min_doc_freq`.
    pub min_doc_freq: i32,
    /// `max_doc_freq`.
    pub max_doc_freq: i32,
    /// `min_word_length`, in UTF-16 units; 0 for none.
    pub min_word_length: i32,
    /// `max_word_length`, in UTF-16 units; 0 for none.
    pub max_word_length: i32,
    /// `stop_words`: words never kept, matched exactly.
    pub stop_words: Option<Vec<String>>,
    /// `analyzer`; none for the first field's search analyzer.
    pub analyzer: Option<String>,
    /// `minimum_should_match`.
    pub minimum_should_match: String,
    /// `boost_terms`; 0 boosts no term.
    pub boost_terms: f32,
    /// `fail_on_unsupported_field`.
    pub fail_on_unsupported_field: bool,
}

fn like_content() -> DslError {
    DslError::illegal("Content of 'like' parameter should either be a string or an object")
}

/// `parseLikeField`: a value's text joins `texts`; a document is refused.
fn like_field(p: &mut Parser<'_>, texts: &mut Vec<String>) -> Result<(), DslError> {
    match p.current_token() {
        Some(Kind::String | Kind::Number | Kind::Bool) => {
            // ALLOC: one text, bounded by the body's recording.
            texts.push(p.text().to_owned());
            Ok(())
        }
        Some(Kind::StartObject) => Err(DslError::unsupported(
            "[more_like_this] a liked or unliked document",
        )),
        _ => Err(like_content()),
    }
}

/// The strings of an array, as `parser.text()` reads each.
fn strings(p: &mut Parser<'_>) -> Result<Vec<String>, DslError> {
    // ALLOC: one entry a string, bounded by the body's recording.
    let mut out = Vec::new();
    loop {
        match p.next_token() {
            Some(Kind::EndArray) | None => return Ok(out),
            Some(Kind::String | Kind::Number | Kind::Bool) => {
                // ALLOC: one string, bounded by the body's recording.
                out.push(p.text().to_owned());
            }
            Some(k) => {
                return Err(DslError::parsing(
                    p.location(),
                    // ALLOC: error path; one message.
                    format!("Can't get text on a {}", k.name()),
                ));
            }
        }
    }
}

/// `MoreLikeThisQueryBuilder.fromXContent`: on the query object's start,
/// ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let mut q = MoreLikeThis {
        fields: None,
        // ALLOC: one entry a text, bounded by the body's recording.
        like: Vec::new(),
        // ALLOC: one entry a text, bounded by the body's recording.
        unlike: Vec::new(),
        max_query_terms: 25,
        min_term_freq: 2,
        min_doc_freq: 5,
        max_doc_freq: i32::MAX,
        min_word_length: 0,
        max_word_length: 0,
        stop_words: None,
        analyzer: None,
        // ALLOC: one spec a query.
        minimum_should_match: "30%".to_owned(),
        boost_terms: 0.0,
        fail_on_unsupported_field: true,
    };
    let mut boost = 1.0;
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            // `VALUE_NULL` is not a value, an array or an object: skipped.
            Some(Kind::Null) => {}
            Some(Kind::StartArray) => match current {
                "fields" => q.fields = Some(strings(p)?),
                "stop_words" => q.stop_words = Some(strings(p)?),
                "like" | "unlike" => loop {
                    match p.next_token() {
                        Some(Kind::EndArray) | None => break,
                        _ if current == "like" => like_field(p, &mut q.like)?,
                        _ => like_field(p, &mut q.unlike)?,
                    }
                },
                _ => return Err(does_not_support(p, "mlt", current)),
            },
            Some(Kind::StartObject) => match current {
                "like" => like_field(p, &mut q.like)?,
                "unlike" => like_field(p, &mut q.unlike)?,
                _ => return Err(does_not_support(p, "mlt", current)),
            },
            Some(_) => match current {
                "like" => like_field(p, &mut q.like)?,
                "unlike" => like_field(p, &mut q.unlike)?,
                "max_query_terms" => q.max_query_terms = int_value(p)?,
                "min_term_freq" => q.min_term_freq = int_value(p)?,
                "min_doc_freq" => q.min_doc_freq = int_value(p)?,
                "max_doc_freq" => q.max_doc_freq = int_value(p)?,
                "min_word_length" => q.min_word_length = int_value(p)?,
                "max_word_length" => q.max_word_length = int_value(p)?,
                // ALLOC: one name a query.
                "analyzer" => q.analyzer = Some(p.text().to_owned()),
                // ALLOC: one spec a query.
                "minimum_should_match" => q.minimum_should_match = p.text().to_owned(),
                "boost_terms" => q.boost_terms = float_value(p)?,
                "include" => {
                    bool_value(p)?;
                }
                "fail_on_unsupported_field" => q.fail_on_unsupported_field = bool_value(p)?,
                "boost" => boost = float_value(p)?,
                "_name" => name_value(p)?,
                _ => return Err(does_not_support(p, "mlt", current)),
            },
        }
    }
    if q.like.is_empty() {
        return Err(DslError::parsing(
            p.location(),
            "more_like_this requires 'like' to be specified",
        ));
    }
    if q.fields.as_ref().is_some_and(Vec::is_empty) {
        return Err(DslError::parsing(
            p.location(),
            "more_like_this requires 'fields' to be non-empty",
        ));
    }
    if q.max_query_terms <= 0 {
        return Err(DslError::illegal(
            "requires 'maxQueryTerms' to be greater than 0",
        ));
    }
    // ALLOC: one box a more_like_this query.
    Ok(More::MoreLikeThis(Box::new(q), boost))
}

fn illegal(reason: String) -> Failure {
    Failure::plain("illegal_argument_exception", reason)
}

/// `doToQuery` with like texts only: the fields, then the words of the
/// texts for the searcher to pick from.
pub fn build(cx: &QueryContext<'_>, q: &MoreLikeThis) -> Result<Clause, Failure> {
    let Some(fields) = &q.fields else {
        // The index's default field is `*`.
        const NO_FIELD: &str = "[more_like_this] query cannot infer the field to analyze the free \
             text, you should update the [index.query.default_field] index setting to a field that \
             exists in the mapping or set the [fields] option in the query.";
        // ALLOC: error path; one message.
        return Err(illegal(NO_FIELD.to_owned()));
    };
    // ALLOC: one entry a field, bounded by the body's recording.
    let mut names = Vec::with_capacity(fields.len());
    for field in fields {
        // `SUPPORTED_FIELD_TYPES`: only the mapped type is compared.
        if let Some(f) = cx.mapping.get(field)
            && !matches!(f.ty, FieldType::Text | FieldType::Keyword)
        {
            if q.fail_on_unsupported_field {
                // ALLOC: error path; one message.
                return Err(illegal(format!(
                    "more_like_this only supports text/keyword fields: [{field}]"
                )));
            }
            continue;
        }
        // ALLOC: one name a field.
        names.push(field.clone());
    }
    if q.like.len().saturating_add(q.unlike.len()) > MAX_TEXTS {
        return Err(too_many("like and unlike texts", MAX_TEXTS));
    }
    let Some(first) = names.first() else {
        // `doToQuery` returns null, which a search answers with no hits.
        return Ok(match_none());
    };
    // Above 0 since the parse.
    let max_query_terms = usize::try_from(q.max_query_terms).unwrap_or(0);
    let analyzer = words::Analysis::new(cx, first, q.analyzer.as_deref(), "more_like_this")?;
    let skip = analyzer.skip_terms(&q.unlike)?;
    let counted = analyzer.count(q, &skip)?;
    // ALLOC: one entry a distinct word, at most MAX_WORDS.
    let keys: Vec<&str> = counted.iter().map(|(w, _)| w.as_str()).collect();
    // ALLOC: one entry a distinct word, at most MAX_WORDS.
    let mut ordered = Vec::with_capacity(counted.len());
    for i in java_hash_order(&keys) {
        if let Some(w) = counted.get(i) {
            ordered.push(w.clone());
        }
    }
    let kept = max_query_terms.min(ordered.len()).min(MAX_CLAUSES);
    // ALLOC: one entry a clause count, at most MAX_CLAUSES + 1.
    let mut minimum = Vec::with_capacity(kept.saturating_add(1));
    for n in 0..=kept {
        let n = i32::try_from(n).unwrap_or(i32::MAX);
        minimum.push(calculate_min_should_match(n, &q.minimum_should_match)?);
    }
    let search = MoreLikeThisSearch {
        // ALLOC: one part a more_like_this query.
        parts: vec![MoreLikeThisPart {
            // ALLOC: one group of like texts.
            groups: vec![MoreLikeThisWords {
                fields: names,
                words: ordered,
            }],
            minimum_should_match: minimum,
        }],
        min_term_freq: q.min_term_freq,
        min_doc_freq: q.min_doc_freq,
        max_doc_freq: q.max_doc_freq,
        max_query_terms,
        boost: q.boost_terms != 0.0,
        boost_factor: q.boost_terms,
    };
    // ALLOC: one box a more_like_this query.
    Ok(Clause::Extended(Box::new(
        ExtendedQuery::MoreLikeThisSearch(search),
    )))
}

/// Words in the order they were first seen, with their counts: what a
/// `HashMap` filled in that order holds.
pub(crate) struct Counts {
    /// Each distinct word and its count.
    pub words: Vec<(String, i32)>,
    at: HashMap<String, usize>,
}

impl Counts {
    pub(crate) fn new() -> Self {
        Self {
            // ALLOC: one entry a distinct word, at most MAX_WORDS.
            words: Vec::new(),
            // ALLOC: one entry a distinct word, at most MAX_WORDS.
            at: HashMap::new(),
        }
    }

    /// One more of `word`; false, and nothing kept, when it would be the
    /// distinct word past [`MAX_WORDS`].
    pub(crate) fn add(&mut self, word: &str) -> bool {
        if let Some(&i) = self.at.get(word) {
            if let Some((_, n)) = self.words.get_mut(i) {
                *n = n.saturating_add(1);
            }
            return true;
        }
        if self.words.len() >= MAX_WORDS {
            return false;
        }
        // ALLOC: one key a distinct word.
        self.at.insert(word.to_owned(), self.words.len());
        // ALLOC: one entry a distinct word.
        self.words.push((word.to_owned(), 1));
        true
    }
}

#[cfg(test)]
#[path = "more_like_this_tests.rs"]
mod tests;
