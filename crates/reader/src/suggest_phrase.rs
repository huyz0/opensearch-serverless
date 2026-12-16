//! The `phrase` suggester on one shard: `PhraseSuggester.innerExecute`
//! (server/src/main/java/org/opensearch/search/suggest/phrase/
//! PhraseSuggester.java) and `NoisyChannelSpellChecker.getCorrections` at
//! OpenSearch 3.10.0. The text is analysed as the field is searched; each
//! token's candidates come from the generators, and the best corrections are
//! found by [`crate::suggest_phrase_channel`].

use std::collections::HashMap;
use std::rc::Rc;

use lucene_analysis::Analyzer;
use lucene_search::multi_terms::MultiTerms;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::dsl::suggest::TermSpec;
use crate::dsl::suggest_phrase::{PhraseSpec, default_generator};
use crate::search::ShardError;
use crate::suggest_phrase_channel::{Best, Cand, Generator, MIN_CUTOFF, Set, keep_strongest};
use crate::suggest_phrase_score::Scorer;
use crate::suggest_term::{MAX_INSPECTED, checker, illegal, tokens};

/// The bytes an option holds besides its text's.
const OPTION_BYTES: usize = 64;

/// The bytes a candidate holds besides its word.
const CANDIDATE_BYTES: usize = 96;

/// The bytes a remembered frequency holds, key and slot.
const MEMO_BYTES: usize = 96;

/// The bytes a path of a correction holds for each word.
const WORD_BYTES: usize = 16;

/// One option: a corrected phrase.
#[derive(Clone, Debug, PartialEq)]
pub struct PhraseOption {
    /// The corrected phrase.
    pub text: String,
    /// The phrase with its changed words tagged, when `highlight` asked.
    pub highlighted: Option<String>,
    /// Its score.
    pub score: f32,
}

/// The one entry of a phrase suggestion: the whole text, with its options.
#[derive(Clone, Debug, PartialEq)]
pub struct PhraseEntry {
    /// The text.
    pub text: String,
    /// Where it starts: 0.
    pub offset: i32,
    /// Its length in UTF-16 units.
    pub length: i32,
    /// The score an option must beat: the input phrase's score times the
    /// `confidence`.
    pub cutoff: f64,
    /// The options, the best first.
    pub options: Vec<PhraseOption>,
}

/// One named `phrase` suggestion's answer.
#[derive(Clone, Debug, PartialEq)]
pub struct PhraseSuggestion {
    /// The name it is written under.
    pub name: String,
    /// The options each entry keeps once reduced.
    pub size: usize,
    /// The entries: one.
    pub entries: Vec<PhraseEntry>,
}

/// The generators of `spec`: its own, or the one on its field.
fn generators(spec: &PhraseSpec) -> Vec<TermSpec> {
    if spec.generators.is_empty() {
        // ALLOC: one generator.
        vec![default_generator(&spec.field)]
    } else {
        // ALLOC: one generator each, bounded by the body.
        spec.generators.clone()
    }
}

/// The bytes the answers of `specs` hold until written: the walks of their
/// generators, the candidates of each token, the corrections kept, the
/// remembered frequencies and the options.
pub fn reserved(specs: &[PhraseSpec]) -> usize {
    specs.iter().fold(0usize, |total, spec| {
        let tokens = spec
            .text
            .chars()
            .count()
            .min(crate::suggest_term::MAX_TOKENS);
        let word = spec.text.len().saturating_mul(3).min(32_766);
        // Generators walk one after another: the widest walk is reserved.
        let widest = generators(spec).into_iter().max_by_key(|g| {
            g.size
                .saturating_mul(usize::try_from(g.max_inspections).unwrap_or(0))
        });
        let walks: Vec<TermSpec> = widest
            .into_iter()
            .map(|mut g| {
                // ALLOC: one text, once.
                g.text.clone_from(&spec.text);
                g
            })
            // ALLOC: one generator, once.
            .collect();
        let sets = tokens
            .saturating_mul(spec.shard_size.saturating_add(1))
            .saturating_mul(word.saturating_add(CANDIDATE_BYTES));
        let gram = u32::try_from(spec.gram_size.clamp(1, 3)).unwrap_or(1);
        let memo_entries = tokens
            .saturating_mul(spec.shard_size.saturating_add(1).saturating_pow(gram))
            .saturating_mul(2)
            .min(crate::suggest_phrase_channel::MAX_MEMO);
        let memo_bytes = MEMO_BYTES.saturating_add(word.saturating_mul(gram as usize));
        let kept = spec.shard_size.saturating_mul(
            tokens
                .saturating_mul(WORD_BYTES)
                .saturating_add(word)
                .saturating_add(OPTION_BYTES),
        );
        total
            .saturating_add(crate::suggest_term::reserved(&walks))
            .saturating_add(sets)
            .saturating_add(memo_entries.saturating_mul(memo_bytes))
            .saturating_add(kept)
            .saturating_add(spec.text.len().saturating_mul(2))
            .saturating_add(spec.name.len())
    })
}

/// `Correction.join(separator, preTag, postTag)`: the words with the user's
/// own left as they were; a run of changed words is tagged once.
fn join(words: &[Rc<Cand>], tags: Option<&(String, String)>) -> String {
    // ALLOC: one phrase.
    let mut out = String::new();
    for (i, w) in words.iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        match tags {
            Some((pre, post)) if !w.user_input => {
                if i == 0 || words.get(i.wrapping_sub(1)).is_some_and(|p| p.user_input) {
                    out.push_str(pre);
                }
                out.push_str(&w.term);
                if words.get(i.saturating_add(1)).is_none_or(|n| n.user_input) {
                    out.push_str(post);
                }
            }
            _ => out.push_str(&w.term),
        }
    }
    out
}

fn entry(spec: &PhraseSpec, cutoff: f64, options: Vec<PhraseOption>) -> PhraseEntry {
    PhraseEntry {
        // ALLOC: the text, once.
        text: spec.text.clone(),
        offset: 0,
        length: i32::try_from(spec.text.encode_utf16().count()).unwrap_or(i32::MAX),
        cutoff,
        options,
    }
}

/// The answer of one suggestion.
fn one<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    spec: &PhraseSpec,
    analyzer: &Analyzer,
    (budget, used): (&mut usize, &mut usize),
) -> Result<PhraseEntry, ShardError> {
    let words = tokens(
        shard,
        (&spec.field, spec.analyzer.as_deref(), &spec.text),
        analyzer,
        *budget,
    )?;
    *budget = budget.saturating_sub(words.len());
    let reader = &shard.reader;
    let specs = generators(spec);
    for g in &specs {
        let inspected = g
            .size
            .saturating_mul(usize::try_from(g.max_inspections).unwrap_or(0));
        if inspected > MAX_INSPECTED {
            // ALLOC: error path; one message.
            return Err(illegal(format!(
                "[{}] asks for a generator [size] times [max_inspections] of [{inspected}] \
                 candidates, over the [{MAX_INSPECTED}] this node serves",
                spec.name
            )));
        }
    }
    let max_doc = i64::from(reader.max_doc());
    // ALLOC: error path; one message.
    let engine = |e: lucene_search::Error| ShardError::engine(std::io::Error::other(e.to_string()));
    // ALLOC: bounded by the options kept, at most shard_size.
    let mut gens: Vec<(&TermSpec, Generator<'_, _>)> = Vec::new();
    for g in &specs {
        let Some(terms) = MultiTerms::get_terms(reader, &g.field).map_err(engine)? else {
            continue;
        };
        let sum = terms.sum_total_term_freq();
        // ALLOC: one generator each, bounded by the body.
        gens.push((
            g,
            Generator {
                spec: g,
                reader,
                sum_total_term_freq: if sum == -1 { max_doc } else { sum },
                non_error: f64::from(spec.real_word_error_likelihood),
            },
        ));
    }
    let Some(suggest_terms) = MultiTerms::get_terms(reader, &spec.field).map_err(engine)? else {
        // ALLOC: empty, no allocation.
        return Ok(entry(spec, MIN_CUTOFF, Vec::new()));
    };
    if gens.is_empty() {
        // ALLOC: empty, no allocation.
        return Ok(entry(spec, MIN_CUTOFF, Vec::new()));
    }
    if words.is_empty() || words.len() >= spec.token_limit {
        // ALLOC: empty, no allocation.
        return Ok(entry(spec, MIN_CUTOFF, Vec::new()));
    }
    // ALLOC: one set a token, at most MAX_TOKENS.
    let mut sets: Vec<Set> = Vec::with_capacity(words.len());
    for (term, _, _) in &words {
        let original = Rc::new(gens[0].1.candidate(term, true)?);
        sets.push(Set {
            original,
            // ALLOC: empty, no allocation.
            candidates: Vec::new(),
        });
    }
    for set in &mut sets {
        for (g, generator) in &gens {
            generator.draw(
                set,
                |raise| {
                    let mut c = checker(g)?;
                    if let Some(t) = raise {
                        c.set_threshold_frequency(t)
                            // ALLOC: error path; one message.
                            .map_err(|e| illegal(e.to_string()))?;
                    }
                    Ok(c)
                },
                g.mode,
            )?;
        }
        keep_strongest(set, spec.shard_size);
    }
    let sum = suggest_terms.sum_total_term_freq();
    let size = suggest_terms.size();
    let mut scorer = Scorer {
        reader,
        field: &spec.field,
        vocabulary: if sum == -1 { max_doc } else { sum },
        num_terms: if size == -1 { max_doc } else { size },
        use_total: sum != -1,
        real_word: f64::from(spec.real_word_error_likelihood),
        separator: &spec.separator,
        smoothing: spec.smoothing,
        // ALLOC: bounded by MAX_MEMO entries, reserved up front.
        memo: HashMap::new(),
        scores: *used,
    };
    let mut best = Best {
        scorer: &mut scorer,
        keep: spec.shard_size,
        gram: spec.gram_size,
    };
    let mut cutoff = MIN_CUTOFF;
    if spec.confidence > 0.0 {
        // ALLOC: one path of the user's words.
        let own: Vec<Rc<Cand>> = sets.iter().map(|s| Rc::clone(&s.original)).collect();
        cutoff = best.whole(&own, &sets)? * f64::from(spec.confidence);
    }
    let found = best.find(&sets, spec.max_errors, cutoff);
    *used = scorer.scores;
    let found = found?;
    // ALLOC: bounded by the options kept, at most shard_size.
    let mut options = Vec::new();
    for c in found {
        let score = c.score as f32;
        if f64::from(score) > cutoff {
            options.push(PhraseOption {
                text: join(&c.words, None),
                highlighted: spec.highlight.as_ref().map(|t| join(&c.words, Some(t))),
                score,
            });
        }
    }
    Ok(entry(spec, cutoff, options))
}

/// Each suggestion of `specs` over `shard`: one entry for the whole text,
/// with at most `shard_size` options.
///
/// # Errors
///
/// A field the mapping lacks, as stock; an analyzer or a search this node
/// does not serve; and a failed read of the terms.
pub fn run<S: BlobStore + 'static>(
    shard: &OpenShard<S>,
    specs: &[PhraseSpec],
    analyzer: &Analyzer,
    (budget, used): (&mut usize, &mut usize),
) -> Result<Vec<PhraseSuggestion>, ShardError> {
    // ALLOC: one answer a suggestion, bounded by the request body.
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let entry = one(shard, spec, analyzer, (budget, used))?;
        out.push(PhraseSuggestion {
            // ALLOC: one name a suggestion.
            name: spec.name.clone(),
            size: spec.size,
            // ALLOC: one entry.
            entries: vec![entry],
        });
    }
    Ok(out)
}

#[cfg(test)]
#[path = "suggest_phrase_tests.rs"]
mod tests;
