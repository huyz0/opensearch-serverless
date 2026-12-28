//! The `term` suggester on one shard: `TermSuggester.innerExecute`
//! (server/src/main/java/org/opensearch/search/suggest/term/TermSuggester.java)
//! with `DirectSpellcheckerSettings.createDirectSpellChecker` at OpenSearch
//! 3.10.0. The text is analysed as the field is searched; each token's
//! options come from lucene's `DirectSpellChecker` over the shard's terms,
//! which it reads through the segments the shard holds open.

use std::sync::Arc;

use lucene_analysis::{Analyzer, TokenStream};
use lucene_suggest::spell::direct::{DirectSpellChecker, internal_levenshtein};
use lucene_suggest::spell::distance::{
    JaroWinklerDistance, LevenshteinDistance, LuceneLevenshteinDistance, NGramDistance,
    StringDistance,
};
use lucene_suggest::spell::suggest_word::{SuggestMode, frequency_comparator, score_comparator};

use crate::IndexInfo as _;
use crate::SearchShard;
use crate::ShardKind;
use crate::dsl::suggest::{Distance, Mode, SortBy, TermSpec};
use crate::failure::Failure;
use crate::mapping::FieldType;
use crate::search::ShardError;

/// The most terms one request's suggestions may make together. Each term is
/// one walk of the shard's terms dictionary, so this bounds a request's CPU;
/// stock has no such bound.
pub const MAX_TOKENS: usize = 100;

/// The most candidates one term's walk may queue (`shard_size` times
/// `max_inspections`); stock's default is 25.
pub const MAX_INSPECTED: usize = 10_000;

/// The bytes an option holds besides its term's: the score, the frequency
/// and the string's header.
const OPTION_BYTES: usize = 48;

/// The bytes a term of the text holds besides its own: the entry's offset,
/// length, text header and options' header.
const ENTRY_BYTES: usize = 80;

/// The bytes a candidate of a walk holds besides its term: its score,
/// frequency, boost and the queue's and the seen set's slots.
const CANDIDATE_BYTES: usize = 64;

/// Lucene's `IndexWriter.MAX_TERM_LENGTH`: no term of a shard is longer.
const MAX_TERM_BYTES: usize = 32_766;

/// One option: a term of the shard close to the text's term.
#[derive(Clone, Debug, PartialEq)]
pub struct TermOption {
    /// The suggested term.
    pub text: String,
    /// Its similarity to the text's term.
    pub score: f32,
    /// How many documents hold it.
    pub freq: i32,
}

/// One term of the text, with its options.
#[derive(Clone, Debug, PartialEq)]
pub struct TermEntry {
    /// The term, as analysed.
    pub text: String,
    /// Where it starts in the text, in UTF-16 units.
    pub offset: i32,
    /// Its length in the text, in UTF-16 units.
    pub length: i32,
    /// The options, the best first.
    pub options: Vec<TermOption>,
}

/// One named `term` suggestion's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct TermSuggestion {
    /// The name it is written under.
    pub name: String,
    /// The options each entry keeps once reduced.
    pub size: usize,
    /// How the options are ordered.
    pub sort: SortBy,
    /// One entry a term of the text, in order.
    pub entries: Vec<TermEntry>,
}

pub(crate) fn illegal(reason: String) -> ShardError {
    ShardError::bad_request(Failure::plain("illegal_argument_exception", reason))
}

pub(crate) fn too_many() -> ShardError {
    // ALLOC: error path; one message.
    unsupported(&format!(
        "more than [{MAX_TOKENS}] terms to suggest for in one request"
    ))
}

pub(crate) fn unsupported(what: &str) -> ShardError {
    // ALLOC: error path; one message.
    illegal(format!("{what} is not supported by this node yet"))
}

/// The bytes the answers of `specs` hold until written: for each term the
/// text can make (no more than its characters or [`MAX_TOKENS`]), an entry
/// and `shard_size` options, each option's term at most the text's term and
/// two edits of four bytes; and one walk's candidates, twice for its queue
/// and its seen set, each a term no longer than the text's and two edits.
pub fn reserved(specs: &[TermSpec]) -> usize {
    specs.iter().fold(0usize, |total, spec| {
        let tokens = spec.text.chars().count().min(MAX_TOKENS);
        let text = spec.text.len().saturating_mul(3);
        let option = OPTION_BYTES.saturating_add(8);
        let options = tokens
            .saturating_mul(option)
            .saturating_add(text)
            .saturating_mul(spec.shard_size.min(MAX_INSPECTED));
        let inspected = spec
            .shard_size
            .saturating_mul(usize::try_from(spec.max_inspections).unwrap_or(0))
            .min(MAX_INSPECTED);
        let candidate = spec
            .text
            .len()
            .saturating_add(8)
            .min(MAX_TERM_BYTES)
            .saturating_add(CANDIDATE_BYTES);
        let walk = inspected.saturating_mul(2).saturating_mul(candidate);
        total
            .saturating_add(tokens.saturating_mul(ENTRY_BYTES))
            .saturating_add(text)
            .saturating_add(options)
            .saturating_add(walk)
            .saturating_add(spec.name.len())
    })
}

/// `DirectSpellcheckerSettings.createDirectSpellChecker` for `spec`.
pub(crate) fn checker(spec: &TermSpec) -> Result<DirectSpellChecker, ShardError> {
    let mut c = DirectSpellChecker::new();
    c.set_accuracy(spec.accuracy);
    c.set_comparator(match spec.sort {
        SortBy::Score => score_comparator(),
        SortBy::Frequency => frequency_comparator(),
    });
    let distance: Arc<dyn StringDistance> = match spec.distance {
        Distance::Internal => internal_levenshtein(),
        // ALLOC: one distance a suggestion.
        Distance::DamerauLevenshtein => Arc::new(LuceneLevenshteinDistance::new()),
        // ALLOC: as above.
        Distance::Levenshtein => Arc::new(LevenshteinDistance::new()),
        // ALLOC: as above.
        Distance::Ngram => Arc::new(NGramDistance::new()),
        // ALLOC: as above.
        Distance::JaroWinkler => Arc::new(JaroWinklerDistance::new()),
    };
    c.set_distance(distance);
    // ALLOC: error path; one message.
    let rejected = |e: lucene_search::Error| illegal(e.to_string());
    c.set_max_edits(spec.max_edits).map_err(rejected)?;
    c.set_max_inspections(spec.max_inspections);
    c.set_max_query_frequency(spec.max_term_freq)
        .map_err(rejected)?;
    c.set_min_prefix(spec.prefix_length);
    c.set_min_query_length(spec.min_word_length)
        .map_err(rejected)?;
    c.set_threshold_frequency(spec.min_doc_freq)
        .map_err(rejected)?;
    c.set_lower_case_terms(false);
    Ok(c)
}

/// The terms of `spec`'s text with their offsets, analysed as
/// `SuggestionBuilder.populateCommonFields` picks: the `analyzer` named,
/// else the field's search analyzer.
pub(crate) fn tokens<S: ShardKind>(
    shard: &SearchShard<S>,
    (field_name, analyzer_name, text): (&str, Option<&str>, &str),
    analyzer: &Analyzer,
    budget: usize,
) -> Result<Vec<(String, i32, i32)>, ShardError> {
    let Some(field) = shard.meta.mapping().get(field_name) else {
        // ALLOC: error path; one message.
        return Err(illegal(format!(
            "no mapping found for field [{field_name}]"
        )));
    };
    let keyword = match analyzer_name {
        Some("keyword") => true,
        Some("standard") => false,
        Some(other) => {
            // ALLOC: error path; one message.
            return Err(unsupported(&format!("a suggestion's analyzer [{other}]")));
        }
        None if field.ty == FieldType::Text && (field.analyzer.is_some() || field.diverges()) => {
            return Err(unsupported(
                "a suggestion on a field analysed by an extension",
            ));
        }
        // Only a text field is analysed; every other type is searched as
        // its whole value.
        None => field.ty != FieldType::Text,
    };
    if keyword {
        if budget == 0 {
            return Err(too_many());
        }
        let length = i32::try_from(text.encode_utf16().count()).unwrap_or(i32::MAX);
        // ALLOC: the one term, the text's bytes.
        return Ok(vec![(text.to_owned(), 0, length)]);
    }
    let failed = |e: lucene_analysis::AnalysisError| illegal(e.to_string());
    let mut stream = analyzer.token_stream(field_name, text).map_err(failed)?;
    stream.reset().map_err(failed)?;
    // ALLOC: one term a token, at most MAX_TOKENS.
    let mut out = Vec::new();
    while stream.increment_token().map_err(failed)? {
        if out.len() >= budget {
            return Err(too_many());
        }
        let a = stream.attributes();
        let (start, end) = (a.start_offset(), a.end_offset());
        // ALLOC: one term a token, bounded by the text.
        out.push((a.term().to_owned(), start, end.saturating_sub(start)));
    }
    stream.end().map_err(failed)?;
    stream.close().map_err(failed)?;
    Ok(out)
}

/// Each suggestion of `specs` over `shard`'s terms: an entry for each term
/// of its text, with at most `shard_size` options.
///
/// # Errors
///
/// A field the mapping lacks, as stock; an analyzer or a walk this node does
/// not serve; and a failed read of the terms.
pub fn run<S: ShardKind>(
    shard: &SearchShard<S>,
    specs: &[TermSpec],
    analyzer: &Analyzer,
    budget: &mut usize,
) -> Result<Vec<TermSuggestion>, ShardError> {
    // ALLOC: one answer a suggestion, bounded by the request body.
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let inspected = spec
            .shard_size
            .saturating_mul(usize::try_from(spec.max_inspections).unwrap_or(0));
        if inspected > MAX_INSPECTED {
            // ALLOC: error path; one message.
            return Err(illegal(format!(
                "[{}] asks for [shard_size] times [max_inspections] of [{inspected}] \
                 candidates, over the [{MAX_INSPECTED}] this node serves",
                spec.name
            )));
        }
        let checker = checker(spec)?;
        let mode = match spec.mode {
            Mode::Missing => SuggestMode::SuggestWhenNotInIndex,
            Mode::Popular => SuggestMode::SuggestMorePopular,
            Mode::Always => SuggestMode::SuggestAlways,
        };
        let terms = tokens(
            shard,
            (&spec.field, spec.analyzer.as_deref(), &spec.text),
            analyzer,
            *budget,
        )?;
        *budget = budget.saturating_sub(terms.len());
        // ALLOC: one entry a term, at most MAX_TOKENS.
        let mut entries = Vec::with_capacity(terms.len());
        for (text, offset, length) in terms {
            let words = checker
                .suggest_similar_with_mode(&spec.field, &text, spec.shard_size, &shard.reader, mode)
                // ALLOC: error path; one message.
                .map_err(|e| ShardError::engine(std::io::Error::other(e.to_string())))?;
            entries.push(TermEntry {
                text,
                offset,
                length,
                options: words
                    .into_iter()
                    .map(|w| TermOption {
                        text: w.string,
                        score: w.score,
                        freq: w.freq,
                    })
                    // ALLOC: at most `shard_size` options.
                    .collect(),
            });
        }
        out.push(TermSuggestion {
            // ALLOC: one name a suggestion.
            name: spec.name.clone(),
            size: spec.size,
            sort: spec.sort,
            entries,
        });
    }
    Ok(out)
}

/// `search` run for `source`, with its suggestions. A source of only
/// suggestions (no query and no aggregations) collects no hits and reports
/// a total of 0, as stock's `QueryPhase.execute` does for one.
///
/// # Errors
///
/// What `search` or [`run`] fails with.
pub(crate) fn searched<S: ShardKind>(
    shard: &SearchShard<S>,
    source: &crate::dsl::SearchSource,
    analyzer: &Analyzer,
    search: impl FnOnce(&crate::dsl::SearchSource) -> Result<crate::search::Hits, ShardError>,
) -> Result<crate::search::Hits, ShardError> {
    let Some(specs) = &source.suggest else {
        return search(source);
    };
    let mut budget = MAX_TOKENS;
    let suggest = run(shard, &specs.terms, analyzer, &mut budget)?;
    let phrase =
        crate::suggest_phrase::run(shard, &specs.phrases, analyzer, (&mut budget, &mut 0))?;
    let only = source.query.is_none() && source.aggs.is_empty() && source.pipelines.is_empty();
    let mut hits = if only {
        // No hit is collected, so nothing that orders, narrows or rescores
        // hits is run.
        let none = crate::dsl::SearchSource {
            from: 0,
            size: 0,
            track_total_hits: None,
            // ALLOC: empty, no allocation.
            sort: Vec::new(),
            min_score: None,
            post_filter: None,
            // ALLOC: empty, no allocation.
            rescore: Vec::new(),
            collapse: None,
            // ALLOC: empty, no allocation.
            search_after: Vec::new(),
            terminate_after: 0,
            highlight: None,
            // ALLOC: the request's other options, bounded by its body.
            ..source.clone()
        };
        let mut hits = search(&none)?;
        (hits.total, hits.exact, hits.max_score) = (0, true, None);
        hits.tracked = source.track_total_hits.is_some();
        hits
    } else {
        search(source)?
    };
    hits.suggest = suggest;
    hits.phrase = phrase;
    Ok(hits)
}

#[cfg(test)]
#[path = "suggest_term_tests.rs"]
mod tests;
