//! docs/specs/search-phrase-suggest: the candidates and the path search.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use crate::dsl::suggest_phrase::Smoothing;
use crate::suggest_phrase_score::tests::{cand, counts, scorer};

fn set(original: &str, others: &[(&str, f64)]) -> Set {
    Set {
        original: Rc::new(Cand {
            term: original.to_owned(),
            doc_freq: 1,
            total_term_freq: 0,
            distance: 1.0,
            score: 0.0,
            user_input: true,
        }),
        candidates: others
            .iter()
            .map(|(t, d)| {
                Rc::new(Cand {
                    term: (*t).to_owned(),
                    doc_freq: 1,
                    total_term_freq: 0,
                    distance: *d,
                    score: 0.0,
                    user_input: false,
                })
            })
            .collect(),
    }
}

// AC-2
#[test]
fn the_search_keeps_the_best_paths_best_first_within_the_misspelling_budget() {
    let r = counts();
    let mut s = scorer(&r, Smoothing::Default);
    let mut best = Best {
        scorer: &mut s,
        keep: 3,
        gram: 1,
    };
    let sets = [set("x", &[("a", 0.8), ("b", 0.6)]), set("y", &[("c", 0.7)])];
    // One word may change.
    let found = best.find(&sets, 0.5, MIN_CUTOFF).unwrap();
    let texts: Vec<String> = found
        .iter()
        .map(|c| {
            c.words
                .iter()
                .map(|w| w.term.as_str())
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    assert_eq!(texts.len(), 3);
    assert!(found.windows(2).all(|w| w[0].score >= w[1].score));
    // Never both words changed.
    assert!(!texts.contains(&"a c".to_owned()) && !texts.contains(&"b c".to_owned()));
    // Two may change: every path is a candidate for the three kept.
    let mut s = scorer(&r, Smoothing::Default);
    let mut best = Best {
        scorer: &mut s,
        keep: 10,
        gram: 1,
    };
    let all = best.find(&sets, 2.0, MIN_CUTOFF).unwrap();
    assert_eq!(all.len(), 6);
    // Nothing above a cut-off no path reaches.
    let mut s = scorer(&r, Smoothing::Default);
    let mut best = Best {
        scorer: &mut s,
        keep: 10,
        gram: 1,
    };
    assert!(best.find(&sets, 2.0, 1.0).unwrap().is_empty());
}

// AC-2
#[test]
fn equal_scores_keep_the_earlier_words_and_the_candidates_are_merged_by_word() {
    let mut s = set("x", &[("b", 0.5), ("a", 0.5)]);
    for c in &mut s.candidates {
        Rc::get_mut(c).unwrap().score = 0.5;
    }
    let mut fresh = cand("a", 1);
    Rc::get_mut(&mut fresh).unwrap().score = 0.9;
    add_candidates(&mut s, vec![fresh]);
    let order: Vec<(&str, f64)> = s
        .candidates
        .iter()
        .map(|c| (c.term.as_str(), c.score))
        .collect();
    // The new `a` wins over the old one; the stronger comes first.
    assert_eq!(order, [("a", 0.9), ("b", 0.5)]);
    keep_strongest(&mut s, 1);
    assert_eq!(s.candidates.len(), 1);
}

// AC-2
#[test]
fn a_threshold_follows_stocks_log_curve_and_rounds_like_java() {
    let r = counts();
    let spec = crate::dsl::suggest_phrase::default_generator("f");
    let g = Generator {
        spec: &spec,
        reader: &r,
        sum_total_term_freq: 100,
        non_error: 0.95,
    };
    // `min_doc_freq` 0: a word in no document needs nothing; one in 100
    // needs round(100 * log5(100) + 1) = 287.
    assert_eq!(g.threshold(0), 0);
    assert_eq!(g.threshold(100), 287);
    assert_eq!(java_round(f64::NAN), 0);
    assert_eq!(java_round(-0.5), 0);
    assert_eq!(java_round(2.5), 3);
}
