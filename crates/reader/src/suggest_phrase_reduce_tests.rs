//! docs/specs/search-phrase-suggest: the shards' phrase suggestions made one.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use crate::suggest_reduce::write;

fn option(text: &str, score: f32) -> PhraseOption {
    PhraseOption {
        text: text.to_owned(),
        highlighted: None,
        score,
    }
}

fn shard(text: &str, cutoff: f64, options: Vec<PhraseOption>) -> Vec<PhraseSuggestion> {
    vec![PhraseSuggestion {
        name: "s".to_owned(),
        size: 2,
        entries: vec![PhraseEntry {
            text: text.to_owned(),
            offset: 0,
            length: 4,
            cutoff,
            options,
        }],
    }]
}

// AC-4
#[test]
fn the_shards_options_merge_by_text_with_the_best_score_above_the_greatest_cutoff() {
    let a = shard(
        "abcd",
        0.1,
        vec![option("x", 0.5), option("y", 0.3), option("w", 0.15)],
    );
    let b = shard(
        "abcd",
        0.2,
        vec![option("y", 0.4), option("z", 0.5), option("v", 0.19)],
    );
    let merged = reduce(vec![a, b]).expect("merges");
    let entry = &merged[0].entries[0];
    assert_eq!(entry.cutoff, 0.2);
    // `y` keeps 0.4; `w` and `v` fall under the greatest cut-off; equal
    // scores order by the text's bytes.
    assert_eq!(
        entry.options,
        vec![option("x", 0.5), option("z", 0.5), option("y", 0.4)]
    );
}

// AC-4
#[test]
fn one_shards_answer_is_kept_as_it_is() {
    let a = shard("abcd", 0.1, vec![option("y", 0.3), option("x", 0.5)]);
    let merged = reduce(vec![a.clone()]).expect("kept");
    assert_eq!(merged, a);
    assert!(reduce(Vec::new()).expect("empty").is_empty());
}

// AC-4
#[test]
fn shards_that_analysed_the_text_apart_fail_as_stock_fails() {
    let a = shard("abcd", 0.1, vec![]);
    let b = shard("abce", 0.1, vec![]);
    let e = reduce(vec![a.clone(), b]).expect_err("differs");
    assert!(
        e.contains("Suggest entries have different text actual [abce] expected [abcd]"),
        "{e}"
    );
    let mut two = shard("abcd", 0.1, vec![]);
    let first = two[0].entries[0].clone();
    two[0].entries.push(first);
    let e = reduce(vec![a, two]).expect_err("sizes");
    assert!(
        e.contains("have different sizes actual [2] expected [1]"),
        "{e}"
    );
}

// AC-6
#[test]
fn a_phrase_is_written_with_its_highlight_beside_a_term_suggestion_by_name() {
    let mut phrase = shard(
        "abcd",
        0.1,
        vec![option("x", 0.5), option("y", 0.25), option("z", 0.2)],
    );
    phrase[0].entries[0].options[0].highlighted = Some("<b>x</b>".to_owned());
    let term = vec![crate::suggest_term::TermSuggestion {
        name: "a".to_owned(),
        size: 1,
        sort: crate::dsl::suggest::SortBy::Score,
        entries: Vec::new(),
    }];
    let mut out = Vec::new();
    write(&mut out, &term, &phrase, true).expect("writes");
    assert_eq!(
        String::from_utf8(out).expect("utf8"),
        concat!(
            r#","suggest":{"term#a":[],"#,
            r#""phrase#s":[{"text":"abcd","offset":0,"length":4,"options":["#,
            r#"{"text":"x","highlighted":"<b>x</b>","score":0.5},"#,
            r#"{"text":"y","score":0.25}]}]}"#
        )
    );
    let mut out = Vec::new();
    write(&mut out, &[], &phrase, false).expect("writes");
    assert!(
        String::from_utf8(out)
            .expect("utf8")
            .starts_with(r#","suggest":{"s":[{"text":"abcd""#)
    );
}
