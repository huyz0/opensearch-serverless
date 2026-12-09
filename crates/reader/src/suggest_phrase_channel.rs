//! The noisy channel of the `phrase` suggester on one shard:
//! `DirectCandidateGenerator`, `MultiCandidateGeneratorWrapper`, `WordScorer`
//! with `StupidBackoffScorer` and `LaplaceScorer`, `CandidateScorer` and
//! `Correction` (server/src/main/java/org/opensearch/search/suggest/phrase/)
//! at OpenSearch 3.10.0. Word scores are memoised per term, and the number
//! of scores a request makes is bounded, which stock's search is not.

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;
use std::rc::Rc;

use lucene_search::reader::IndexReader;
use lucene_suggest::spell::suggest_word::SuggestMode;

use crate::dsl::suggest::{Mode, TermSpec};
use crate::search::ShardError;
use crate::suggest_phrase_score::Scorer;

/// The most word scores one request may make; each is at most three term
/// lookups. Stock has no such bound.
pub const MAX_SCORES: usize = 1_000_000;

/// The most term statistics one suggestion remembers.
pub const MAX_MEMO: usize = 100_000;

/// `Double.MIN_VALUE`: the cut-off of an entry with no confidence.
pub const MIN_CUTOFF: f64 = f64::from_bits(1);

/// `DirectCandidateGenerator.LOG_BASE`.
const LOG_BASE: f64 = 5.0;

/// One word the text may have been: `DirectCandidateGenerator.Candidate`.
#[derive(Debug)]
pub struct Cand {
    /// The word.
    pub term: String,
    /// Its `TermStats.docFreq`.
    pub doc_freq: i32,
    /// Its `TermStats.totalTermFreq`.
    pub total_term_freq: i64,
    /// The channel score: 1.0 for the user's own word, else the distance.
    pub distance: f64,
    /// `errorScore * (ttf + 1) / (dictionary size + 1)`.
    pub score: f64,
    /// Whether the user wrote it.
    pub user_input: bool,
}

/// A token's own word and its candidates, the strongest first.
pub struct Set {
    /// What the user wrote.
    pub original: Rc<Cand>,
    /// What it may have been.
    pub candidates: Vec<Rc<Cand>>,
}

fn engine(e: &lucene_search::Error) -> ShardError {
    // ALLOC: error path; one message.
    ShardError::engine(std::io::Error::other(e.to_string()))
}

/// `Math.round(double)` into an int range: NaN is 0, the rest floor(x+0.5)
/// saturated.
fn java_round(x: f64) -> i64 {
    if x.is_nan() {
        return 0;
    }
    // ARITH: float; the `as` saturates at the i64 range, as Java's cast does.
    (x + 0.5).floor() as i64
}

/// The frequency of a term as the statistics of one field read it.
pub struct Stats<'a, R: IndexReader + ?Sized> {
    /// The shard's reader.
    pub reader: &'a R,
    /// The field.
    pub field: &'a str,
}

impl<R: IndexReader + ?Sized> Stats<'_, R> {
    /// `internalTermStats`: the documents and total frequency of `term`.
    ///
    /// # Errors
    /// A failed read of the terms.
    pub fn of(&self, term: &str) -> Result<(i32, i64), ShardError> {
        let df = self
            .reader
            .doc_freq(self.field, term.as_bytes())
            .map_err(|e| engine(&e))?;
        let df = i32::try_from(df).unwrap_or(i32::MAX);
        if df <= 0 {
            return Ok((0, 0));
        }
        let ttf = self
            .reader
            .total_term_freq(self.field, term.as_bytes())
            .map_err(|e| engine(&e))?;
        Ok((df, if ttf < 0 { i64::from(df) } else { ttf }))
    }
}

/// `DirectCandidateGenerator` over one field: draws a word's candidates
/// with `DirectSpellChecker`.
pub struct Generator<'a, R: IndexReader + ?Sized> {
    /// The generator's options.
    pub spec: &'a TermSpec,
    /// The shard's reader.
    pub reader: &'a R,
    /// `getSumTotalTermFreq`, or the document count when unknown.
    pub sum_total_term_freq: i64,
    /// The channel score of a word that is no error.
    pub non_error: f64,
}

impl<R: IndexReader + ?Sized> Generator<'_, R> {
    fn stats(&self) -> Stats<'_, R> {
        Stats {
            reader: self.reader,
            field: &self.spec.field,
        }
    }

    /// `score(termStats, errorScore, dictionarySize)`.
    pub fn score(&self, total_term_freq: i64, error: f64) -> f64 {
        // ARITH: float.
        error * ((total_term_freq as f64 + 1.0) / (self.sum_total_term_freq as f64 + 1.0))
    }

    /// `createCandidate(term, userInput)`: a word with the channel score 1.
    ///
    /// # Errors
    /// A failed read of the terms.
    pub fn candidate(&self, term: &str, user_input: bool) -> Result<Cand, ShardError> {
        let (doc_freq, ttf) = self.stats().of(term)?;
        Ok(Cand {
            // ALLOC: one word a token.
            term: term.to_owned(),
            doc_freq,
            total_term_freq: ttf,
            distance: 1.0,
            score: self.score(ttf, 1.0),
            user_input,
        })
    }

    /// `thresholdTermFrequency`: the frequency a candidate must reach, for
    /// a word in `doc_freq` documents.
    fn threshold(&self, doc_freq: i32) -> i32 {
        if doc_freq <= 0 {
            return 0;
        }
        let max_doc = i64::from(self.reader.max_doc());
        let t = self.spec.min_doc_freq;
        let plateau = if t >= 1.0 {
            // ARITH: none; the cast truncates as Java's.
            i64::from(t as i32)
        } else {
            // ARITH: float; the cast truncates as Java's.
            (max_doc as f32 * t) as i64
        };
        // ARITH: float; log10 of a non-positive is NaN or -inf, which Java rounds to 0.
        let gap = f64::from(doc_freq) - plateau as f64;
        let x = f64::from(doc_freq) * (gap.log10() * (1.0 / LOG_BASE.log10())) + 1.0;
        let r = java_round(x).clamp(0, i64::from(i32::MAX));
        i32::try_from(r).unwrap_or(i32::MAX)
    }

    /// `drawCandidates(set)`: the words near the set's own, added to it.
    ///
    /// # Errors
    /// A failed read of the terms.
    pub fn draw(
        &self,
        set: &mut Set,
        checker: impl Fn(
            Option<f32>,
        )
            -> Result<lucene_suggest::spell::direct::DirectSpellChecker, ShardError>,
        mode: Mode,
    ) -> Result<(), ShardError> {
        // Stock reads it from the original word's stats, made by the first generator.
        let doc_freq = set.original.doc_freq;
        let mut raise = None;
        if mode != Mode::Always {
            let threshold = self.threshold(doc_freq);
            if threshold == i32::MAX {
                return Ok(());
            }
            #[allow(clippy::cast_precision_loss)]
            let t = threshold as f32;
            if self.spec.min_doc_freq < t {
                raise = Some(t);
            }
        }
        let spell = checker(raise)?;
        let suggest = match mode {
            Mode::Missing => SuggestMode::SuggestWhenNotInIndex,
            Mode::Popular => SuggestMode::SuggestMorePopular,
            Mode::Always => SuggestMode::SuggestAlways,
        };
        let words = spell
            .suggest_similar_with_mode(
                &self.spec.field,
                &set.original.term,
                self.spec.size,
                self.reader,
                suggest,
            )
            .map_err(|e| engine(&e))?;
        // ALLOC: at most `size` candidates.
        let mut fresh: Vec<Rc<Cand>> = Vec::with_capacity(words.len());
        for w in words {
            let (doc_freq, ttf) = self.stats().of(&w.string)?;
            let distance = f64::from(w.score);
            fresh.push(Rc::new(Cand {
                term: w.string,
                doc_freq,
                total_term_freq: ttf,
                distance,
                score: self.score(ttf, distance),
                user_input: false,
            }));
        }
        add_candidates(set, fresh);
        Ok(())
    }
}

/// `CandidateSet.addCandidates`: the new candidates and the old merged by
/// word (a new one wins), the strongest first, then the earlier word.
pub fn add_candidates(set: &mut Set, fresh: Vec<Rc<Cand>>) {
    // ALLOC: bounded by the candidates of the set and the new ones.
    let mut merged: Vec<Rc<Cand>> =
        Vec::with_capacity(fresh.len().saturating_add(set.candidates.len()));
    // ALLOC: one word a candidate, bounded by the candidates merged.
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for c in fresh.into_iter().chain(std::mem::take(&mut set.candidates)) {
        // ALLOC: as above.
        if seen.insert(c.term.clone()) {
            merged.push(c);
        }
    }
    merged.sort_by(|a, b| {
        b.score
            .total_cmp(&a.score)
            .then_with(|| a.term.as_bytes().cmp(b.term.as_bytes()))
    });
    set.candidates = merged;
}

/// `MultiCandidateGeneratorWrapper.reduce`: the strongest `n` candidates.
pub fn keep_strongest(set: &mut Set, n: usize) {
    if set.candidates.len() > n {
        set.candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
        set.candidates.truncate(n);
    }
}

/// `Correction`: a score and the words of a path.
pub struct Correction {
    /// The score.
    pub score: f64,
    /// The words.
    pub words: Vec<Rc<Cand>>,
}

impl Correction {
    /// `compareTo`: the lower score first; equal scores order the later
    /// words first.
    fn cmp_to(&self, score: f64, words: &[Rc<Cand>]) -> Ordering {
        if self.score.total_cmp(&score) == Ordering::Equal {
            for (a, b) in self.words.iter().zip(words) {
                let c = a.term.as_bytes().cmp(b.term.as_bytes());
                if c != Ordering::Equal {
                    return c.reverse();
                }
            }
            return self.words.len().cmp(&words.len());
        }
        self.score.total_cmp(&score)
    }
}

impl PartialEq for Correction {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}
impl Eq for Correction {}
impl PartialOrd for Correction {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Correction {
    fn cmp(&self, other: &Self) -> Ordering {
        self.cmp_to(other.score, &other.words)
    }
}

/// `CandidateScorer`: the best paths through the candidate sets.
pub struct Best<'a, 'b, R: IndexReader + ?Sized> {
    /// The word scorer.
    pub scorer: &'b mut Scorer<'a, R>,
    /// The corrections kept (`shard_size`).
    pub keep: usize,
    /// `gram_size`.
    pub gram: usize,
}

impl<R: IndexReader + ?Sized> Best<'_, '_, R> {
    /// `score(path, sets)`: the score of one whole path.
    ///
    /// # Errors
    /// As [`Scorer::score`].
    pub fn whole(&mut self, path: &[Rc<Cand>], sets: &[Set]) -> Result<f64, ShardError> {
        let mut total = 0.0;
        for at in 0..sets.len() {
            total += self.scorer.score(path, at, self.gram)?;
        }
        Ok(total.exp())
    }

    /// `findBestCandiates`: the best paths, best first.
    ///
    /// # Errors
    /// As [`Scorer::score`].
    pub fn find(
        &mut self,
        sets: &[Set],
        error_fraction: f32,
        cutoff: f64,
    ) -> Result<Vec<Correction>, ShardError> {
        if sets.is_empty() {
            // ALLOC: empty, no allocation.
            return Ok(Vec::new());
        }
        let misspellings = if error_fraction >= 1.0 {
            // ARITH: none; the cast truncates as Java's.
            error_fraction as i64
        } else {
            // ARITH: float; `Math.round(float)`.
            java_round(f64::from(error_fraction * sets.len() as f32))
        };
        // ALLOC: at most `keep` corrections.
        let mut heap: BinaryHeap<Reverse<Correction>> = BinaryHeap::new();
        let mut path: Vec<Rc<Cand>> = Vec::with_capacity(sets.len());
        self.walk(sets, &mut path, misspellings.max(1), &mut heap, cutoff, 0.0)?;
        // ALLOC: bounded by the entries it is made from.
        let mut out: Vec<Correction> = heap.into_iter().map(|r| r.0).collect();
        out.sort_by(|a, b| b.cmp(a));
        Ok(out)
    }

    fn top(
        &self,
        path: &[Rc<Cand>],
        heap: &mut BinaryHeap<Reverse<Correction>>,
        cutoff: f64,
        sum: f64,
    ) {
        let score = sum.exp();
        if score > cutoff {
            if heap.len() < self.keep {
                heap.push(Reverse(Correction {
                    score,
                    // ALLOC: one path of at most `token_limit` words, at most `keep` kept.
                    words: path.to_vec(),
                }));
            } else if heap
                .peek()
                .is_some_and(|t| t.0.cmp_to(score, path) == Ordering::Less)
            {
                heap.pop();
                heap.push(Reverse(Correction {
                    score,
                    // ALLOC: as above.
                    words: path.to_vec(),
                }));
            }
        }
    }

    fn walk(
        &mut self,
        sets: &[Set],
        path: &mut Vec<Rc<Cand>>,
        left: i64,
        heap: &mut BinaryHeap<Reverse<Correction>>,
        cutoff: f64,
        sum: f64,
    ) -> Result<(), ShardError> {
        let ord = path.len();
        let Some(current) = sets.get(ord) else {
            return Ok(());
        };
        let last = ord.saturating_add(1) == sets.len();
        let gram = self.gram;
        let step = |me: &mut Self, path: &mut Vec<Rc<Cand>>, c: &Rc<Cand>| {
            path.push(Rc::clone(c));
            let s = me.scorer.score(path, ord, gram);
            path.pop();
            s
        };
        if last {
            // ALLOC: at most a few entries, bounded by the shards and words.
            let mut all = vec![Rc::clone(&current.original)];
            if left > 0 {
                all.extend(current.candidates.iter().cloned());
            }
            for c in &all {
                let s = step(self, path, c)?;
                path.push(Rc::clone(c));
                self.top(path, heap, cutoff, sum + s);
                path.pop();
            }
            return Ok(());
        }
        let own = Rc::clone(&current.original);
        let s = step(self, path, &own)?;
        path.push(own);
        let next = if left > 0 { left } else { 0 };
        self.walk(sets, path, next, heap, cutoff, sum + s)?;
        path.pop();
        if left > 0 {
            for c in &current.candidates {
                let s = step(self, path, c)?;
                path.push(Rc::clone(c));
                self.walk(sets, path, left.saturating_sub(1), heap, cutoff, sum + s)?;
                path.pop();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "suggest_phrase_channel_tests.rs"]
mod tests;
