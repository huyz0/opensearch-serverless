//! The word scorers of the `phrase` suggester: `WordScorer`,
//! `StupidBackoffScorer` and `LaplaceScorer`
//! (server/src/main/java/org/opensearch/search/suggest/phrase/) at OpenSearch
//! 3.10.0, with a memo of the term frequencies it reads and a bound on the
//! scores a request makes, which stock's search does not have.

use std::collections::HashMap;
use std::rc::Rc;

use lucene_search::reader::IndexReader;

use crate::dsl::suggest_phrase::Smoothing;
use crate::search::ShardError;
use crate::suggest_phrase_channel::{Cand, MAX_MEMO, MAX_SCORES, Stats};

/// `WordScorer` and its smoothing, with a memo of term frequencies.
pub struct Scorer<'a, R: IndexReader + ?Sized> {
    /// The shard's reader.
    pub reader: &'a R,
    /// The scored field.
    pub field: &'a str,
    /// `getSumTotalTermFreq`, or the document count when unknown.
    pub vocabulary: i64,
    /// `terms.size()`, or the document count when unknown.
    pub num_terms: i64,
    /// Whether a frequency is the total (known) or the document count.
    pub use_total: bool,
    /// `realWordLikelihood`.
    pub real_word: f64,
    /// The separator of the joined n-grams.
    pub separator: &'a str,
    /// The smoothing model.
    pub smoothing: Smoothing,
    /// The frequencies read so far.
    pub memo: HashMap<String, i64>,
    /// The scores made.
    pub scores: usize,
}

impl<R: IndexReader + ?Sized> Scorer<'_, R> {
    fn frequency(&mut self, term: &str) -> Result<i64, ShardError> {
        if let Some(f) = self.memo.get(term) {
            return Ok(*f);
        }
        let stats = Stats {
            reader: self.reader,
            field: self.field,
        };
        let (df, ttf) = stats.of(term)?;
        let f = if self.use_total { ttf } else { i64::from(df) };
        if self.memo.len() < MAX_MEMO {
            // ALLOC: bounded by MAX_MEMO entries.
            self.memo.insert(term.to_owned(), f);
        }
        Ok(f)
    }

    fn joined(&mut self, words: &[&str]) -> Result<i64, ShardError> {
        // ALLOC: one n-gram's bytes, at most three words and two separators.
        let mut key = String::new();
        for (i, w) in words.iter().enumerate() {
            if i > 0 {
                key.push_str(self.separator);
            }
            key.push_str(w);
        }
        self.frequency(&key)
    }

    fn unigram(&mut self, w: &Cand) -> Result<f64, ShardError> {
        let f = self.frequency(&w.term)? as f64;
        // ARITH: float.
        Ok(match self.smoothing {
            Smoothing::Laplace(a) => (a + f) / (self.vocabulary as f64 + a * self.num_terms as f64),
            _ => (1.0 + f) / (self.vocabulary as f64 + self.num_terms as f64),
        })
    }

    fn discount(&self) -> f64 {
        match self.smoothing {
            Smoothing::StupidBackoff(d) => d,
            // `DEFAULT_SCORER` passes the float 0.4f.
            _ => f64::from(0.4_f32),
        }
    }

    fn bigram(&mut self, w: &Cand, w1: &Cand) -> Result<f64, ShardError> {
        match self.smoothing {
            Smoothing::Laplace(a) => {
                let f = self.joined(&[&w1.term, &w.term])? as f64;
                // ARITH: float.
                Ok((a + f) / (w1.total_term_freq as f64 + a * self.num_terms as f64))
            }
            _ => {
                let count = self.joined(&[&w1.term, &w.term])?;
                if count < 1 {
                    return Ok(self.discount() * self.unigram(w)?);
                }
                // ARITH: float.
                Ok(count as f64 / (w1.total_term_freq as f64 + 0.000_000_000_01))
            }
        }
    }

    fn trigram(&mut self, w: &Cand, w1: &Cand, w2: &Cand) -> Result<f64, ShardError> {
        match self.smoothing {
            Smoothing::Laplace(a) => {
                let tri = self.joined(&[&w2.term, &w1.term, &w.term])? as f64;
                let bi = self.joined(&[&w1.term, &w.term])? as f64;
                // ARITH: float.
                Ok((a + tri) / (bi + a * self.num_terms as f64))
            }
            _ => {
                let bi = self.joined(&[&w1.term, &w.term])?;
                if bi < 1 {
                    return Ok(self.discount() * self.unigram(w)?);
                }
                let tri = self.joined(&[&w2.term, &w1.term, &w.term])?;
                if tri < 1 {
                    // ARITH: float.
                    return Ok(self.discount()
                        * (bi as f64 / (w1.total_term_freq as f64 + 0.000_000_000_01)));
                }
                // ARITH: float.
                Ok(tri as f64 / (bi as f64 + 0.000_000_000_01))
            }
        }
    }

    /// `WordScorer.score(path, sets, at, gramSize)`: the log of the word's
    /// channel score times its language score.
    ///
    /// # Errors
    /// A failed read of the terms, or a request past [`MAX_SCORES`].
    pub fn score(&mut self, path: &[Rc<Cand>], at: usize, gram: usize) -> Result<f64, ShardError> {
        self.scores = self.scores.saturating_add(1);
        if self.scores > MAX_SCORES {
            return Err(too_many_scores());
        }
        let Some(word) = path.get(at) else {
            return Ok(0.0);
        };
        let channel = if word.distance == 1.0 {
            self.real_word
        } else {
            word.distance
        };
        let before = |back: usize| at.checked_sub(back).and_then(|i| path.get(i));
        let lm = match (before(1), before(2)) {
            (Some(w1), Some(w2)) if gram > 2 => self.trigram(word, w1, w2)?,
            (Some(w1), _) if gram > 1 => self.bigram(word, w1)?,
            _ => self.unigram(word)?,
        };
        Ok((channel * lm).log10())
    }
}

fn too_many_scores() -> ShardError {
    ShardError::bad_request(crate::failure::Failure::plain(
        "illegal_argument_exception",
        // ALLOC: error path; one message.
        format!(
            "a [phrase] suggestion that scores more than [{MAX_SCORES}] candidate words \
             is not supported by this node yet"
        ),
    ))
}

#[cfg(test)]
#[path = "suggest_phrase_score_tests.rs"]
pub(crate) mod tests;
