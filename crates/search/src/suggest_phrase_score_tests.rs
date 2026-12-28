//! docs/specs/search-phrase-suggest: the word scorers.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use lucene_search::reader::{CacheHelper, IndexReader, LeafReaderContext};

use super::*;

/// A reader that knows only the frequencies it was given.
pub(crate) struct Counts(HashMap<&'static str, i64>);

impl IndexReader for Counts {
    fn max_doc(&self) -> i32 {
        100
    }
    fn num_docs(&self) -> i32 {
        100
    }
    fn leaves(&self) -> Vec<LeafReaderContext<'_>> {
        Vec::new()
    }
    fn reader_cache_helper(&self) -> Option<&CacheHelper> {
        None
    }
    fn doc_freq(&self, _: &str, term: &[u8]) -> lucene_search::Result<i64> {
        Ok(self
            .0
            .get(std::str::from_utf8(term).unwrap_or(""))
            .map_or(0, |f| (*f).min(3)))
    }
    fn total_term_freq(&self, _: &str, term: &[u8]) -> lucene_search::Result<i64> {
        Ok(self
            .0
            .get(std::str::from_utf8(term).unwrap_or(""))
            .copied()
            .unwrap_or(0))
    }
}

pub(crate) fn counts() -> Counts {
    Counts(HashMap::from([
        ("a", 10),
        ("b", 20),
        ("c", 5),
        ("a_b", 4),
        ("a_b_c", 2),
        ("b_c", 0),
        ("z_a_b", 2),
    ]))
}

pub(crate) fn cand(term: &str, ttf: i64) -> Rc<Cand> {
    Rc::new(Cand {
        term: term.to_owned(),
        doc_freq: 1,
        total_term_freq: ttf,
        distance: 1.0,
        score: 0.0,
        user_input: false,
    })
}

pub(crate) fn scorer(reader: &Counts, smoothing: Smoothing) -> Scorer<'_, Counts> {
    Scorer {
        reader,
        field: "f",
        vocabulary: 1000,
        num_terms: 50,
        use_total: true,
        real_word: 0.9,
        separator: "_",
        smoothing,
        memo: HashMap::new(),
        scores: 0,
    }
}

pub(crate) fn close(a: f64, b: f64) {
    assert!((a - b).abs() < 1e-12, "{a} != {b}");
}

// AC-2
#[test]
fn stupid_backoff_uses_the_ngram_or_backs_off_by_the_discount() {
    let r = counts();
    let (a, b, c) = (cand("a", 10), cand("b", 20), cand("c", 5));
    let mut s = scorer(&r, Smoothing::StupidBackoff(0.3));
    // A word with no history: add-one over the vocabulary and the terms.
    close(s.unigram(&c).unwrap(), 6.0 / 1050.0);
    // `a_b` seen 4 times, `a` 10 times in all.
    close(s.bigram(&b, &a).unwrap(), 4.0 / (10.0 + 1e-11));
    // `b_c` never seen: the unigram of `c` at the discount.
    close(s.bigram(&c, &b).unwrap(), 0.3 * (6.0 / 1050.0));
    // `b_c` is unseen, so the trigram `a_b_c` is not looked up either.
    close(s.trigram(&c, &b, &a).unwrap(), 0.3 * (6.0 / 1050.0));
    // Seen bigram `a_b` and trigram `z_a_b`: the trigram over the bigram.
    let z = cand("z", 1);
    close(s.trigram(&b, &a, &z).unwrap(), 2.0 / (4.0 + 1e-11));
    // Seen bigram, unseen trigram `a_a_b`: the bigram's share at the discount.
    close(s.trigram(&b, &a, &a).unwrap(), 0.3 * (4.0 / (10.0 + 1e-11)));
}

// AC-2
#[test]
fn the_default_scorer_discounts_by_the_float_point_four() {
    let r = counts();
    let (b, c) = (cand("b", 20), cand("c", 5));
    let mut s = scorer(&r, Smoothing::Default);
    close(
        s.bigram(&c, &b).unwrap(),
        f64::from(0.4_f32) * (6.0 / 1050.0),
    );
    let mut s = scorer(&r, Smoothing::StupidBackoff(0.4));
    close(s.bigram(&c, &b).unwrap(), 0.4 * (6.0 / 1050.0));
}

// AC-2
#[test]
fn laplace_smooths_every_order_with_its_alpha() {
    let r = counts();
    let (a, b, c) = (cand("a", 10), cand("b", 20), cand("c", 5));
    let mut s = scorer(&r, Smoothing::Laplace(0.5));
    close(s.unigram(&c).unwrap(), 5.5 / (1000.0 + 25.0));
    // `a_b` over the total frequency of `a`.
    close(s.bigram(&b, &a).unwrap(), 4.5 / (10.0 + 25.0));
    // `a_b_c` (twice) over `b_c` (never) plus the smoothing.
    close(s.trigram(&c, &b, &a).unwrap(), 2.5 / 25.0);
}

// AC-2
#[test]
fn a_frequency_is_the_document_count_when_no_total_is_known() {
    let r = counts();
    let mut s = scorer(&r, Smoothing::Default);
    s.use_total = false;
    // `doc_freq` caps at 3 in the fake.
    close(s.unigram(&cand("b", 20)).unwrap(), 4.0 / 1050.0);
}

// AC-5
#[test]
fn a_request_past_the_score_budget_is_refused_and_a_memo_holds_its_size() {
    let r = counts();
    let mut s = scorer(&r, Smoothing::Default);
    s.scores = MAX_SCORES;
    let path = [cand("a", 10)];
    let e = s.score(&path, 0, 1).expect_err("over the budget");
    assert!(
        format!("{e:?}").contains("is not supported by this node yet"),
        "{e:?}"
    );
    let mut s = scorer(&r, Smoothing::Default);
    for i in 0..MAX_MEMO.saturating_add(10) {
        s.frequency(&format!("t{i}")).unwrap();
    }
    assert_eq!(s.memo.len(), MAX_MEMO);
}
