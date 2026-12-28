//! The words of `more_like_this`'s texts: `XMoreLikeThis.addTermFrequencies`
//! over the like texts and `MoreLikeThisQuery.handleUnlike` over the unlike
//! texts, both analysed as the first field's text.

use std::collections::HashSet;

use lucene_analysis::TokenStream;

use super::{Counts, MAX_TOKENS_PARSED, MAX_WORDS, MoreLikeThis, too_many};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, unsupported};
use crate::mapping::FieldType;

/// How a text becomes words.
pub(in crate::dsl::queries) enum Analysis<'a> {
    /// A built-in analyzer.
    Builtin(&'a lucene_analysis::Analyzer, &'a str),
    /// A pinned analyzer, by name.
    Pinned(&'a dyn crate::pinned::PinnedTokens, &'a str),
    /// A `keyword` field's: the whole text is one word.
    Keyword,
}

fn analysis_failure(e: impl std::fmt::Display) -> Failure {
    // ALLOC: error path; one message.
    Failure::plain("illegal_argument_exception", e.to_string())
}

impl<'a> Analysis<'a> {
    /// The analyzer `analyzer` names, else the search analyzer of `field`.
    /// `query` names the query in the refusal of another analyzer.
    pub(in crate::dsl::queries) fn new(
        cx: &QueryContext<'a>,
        field: &'a str,
        analyzer: Option<&str>,
        query: &str,
    ) -> Result<Self, Failure> {
        match analyzer {
            Some("standard") => return Ok(Self::Builtin(cx.analyzer, field)),
            Some(_) => {
                // ALLOC: error path; one message.
                return Err(unsupported(&format!(
                    "[{query}] an [analyzer] other than [standard]"
                )));
            }
            None => {}
        }
        let Some(f) = cx.mapping.get(field) else {
            return Ok(Self::Builtin(cx.analyzer, field));
        };
        if f.ty == FieldType::Keyword {
            return Ok(Self::Keyword);
        }
        if f.diverges() {
            return Err(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "[more_like_this] on field [{field}], which reads a query apart from its index analyzer, is not supported by this node yet"
                ),
            ));
        }
        let Some(pin) = f.analyzer.as_deref() else {
            return Ok(Self::Builtin(cx.analyzer, field));
        };
        cx.mark_volatile();
        let Some(pinned) = cx.pinned else {
            return Err(Failure::plain(
                "extension_unavailable",
                // ALLOC: error path; one message.
                format!("field [{field}] is analysed by [{pin}], which this node cannot run"),
            ));
        };
        Ok(Self::Pinned(pinned, pin))
    }

    /// Calls `each` with every word of `text` until it answers false.
    pub(in crate::dsl::queries) fn words(
        &self,
        text: &str,
        mut each: impl FnMut(&str) -> bool,
    ) -> Result<(), Failure> {
        match self {
            Self::Keyword => {
                each(text);
                Ok(())
            }
            Self::Pinned(pinned, pin) => {
                // ALLOC: the pin's tokens of one text, bounded by the text.
                let tokens = pinned.tokens(pin, text).map_err(|why| {
                    let kind = if why.starts_with("extension_busy") {
                        "extension_busy"
                    } else {
                        "extension_unavailable"
                    };
                    Failure::plain(kind, why)
                })?;
                for t in &tokens {
                    if !each(&t.term) {
                        break;
                    }
                }
                Ok(())
            }
            Self::Builtin(analyzer, field) => {
                let mut ts = analyzer
                    .token_stream(field, text)
                    .map_err(analysis_failure)?;
                ts.reset().map_err(analysis_failure)?;
                while ts.increment_token().map_err(analysis_failure)? {
                    if !each(ts.attributes().term()) {
                        break;
                    }
                }
                ts.end().map_err(analysis_failure)?;
                Ok(())
            }
        }
    }

    /// `handleUnlike`: every word of the unlike texts.
    pub(super) fn skip_terms(&self, unlike: &[String]) -> Result<HashSet<String>, Failure> {
        // ALLOC: one entry a distinct unlike word, at most MAX_WORDS.
        let mut skip = HashSet::new();
        let mut over = false;
        for text in unlike {
            self.words(text, |w| {
                if !skip.contains(w) {
                    if skip.len() >= MAX_WORDS {
                        over = true;
                        return false;
                    }
                    // ALLOC: one entry a distinct unlike word.
                    skip.insert(w.to_owned());
                }
                true
            })?;
            if over {
                return Err(too_many("distinct unlike words", MAX_WORDS));
            }
        }
        Ok(skip)
    }

    /// `addTermFrequencies` over each like text: its first
    /// [`MAX_TOKENS_PARSED`] tokens, less noise and skipped words, counted
    /// in the order first seen.
    pub(super) fn count(
        &self,
        q: &MoreLikeThis,
        skip: &HashSet<String>,
    ) -> Result<Vec<(String, i32)>, Failure> {
        let mut counts = Counts::new();
        let stops = q.stop_words.as_ref().map(|s| {
            // ALLOC: one entry a stop word, bounded by the body's recording.
            s.iter().map(String::as_str).collect::<HashSet<&str>>()
        });
        let mut over = false;
        for text in &q.like {
            let mut seen = 0usize;
            self.words(text, |w| {
                seen = seen.saturating_add(1);
                if seen > MAX_TOKENS_PARSED {
                    return false;
                }
                if !is_noise(q, stops.as_ref(), w) && !skip.contains(w) && !counts.add(w) {
                    over = true;
                    return false;
                }
                true
            })?;
            if over {
                return Err(too_many("distinct like words", MAX_WORDS));
            }
        }
        Ok(counts.words)
    }
}

/// `isNoiseWord`: too short, too long (in UTF-16 units), or a stop word.
fn is_noise(q: &MoreLikeThis, stops: Option<&HashSet<&str>>, word: &str) -> bool {
    let len = i64::try_from(word.encode_utf16().count()).unwrap_or(i64::MAX);
    if q.min_word_length > 0 && len < i64::from(q.min_word_length) {
        return true;
    }
    if q.max_word_length > 0 && len > i64::from(q.max_word_length) {
        return true;
    }
    stops.is_some_and(|s| s.contains(word))
}
