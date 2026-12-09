//! docs/specs/search-phrase-suggest: the `phrase` suggester on one shard.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

// ARITH: test arithmetic over small counts.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs};

use super::*;
use crate::dsl::parse_chunks;
use crate::search::{Hits, search};
use crate::{OpenShard, open_shard};

fn shard(name: &str) -> OpenShard<Emulator> {
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    // Four segments of 50 documents; `x0` holds `w<i % 50> u<7i % 13>`.
    for (key, bytes) in blobs("", &Spec::new(name, 200).segments_of(50).with_texts(1)) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = Arc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(Arc::new(store), cache, "", name, 0).expect("opens")
}

fn run_body(shard: &OpenShard<Emulator>, body: &str) -> Result<Hits, crate::search::ShardError> {
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

/// The corpus: 200 documents of `w<i % 50> u<7i % 13>`, four segments, so
/// the vocabulary is 400 occurrences and `terms.size()` is unknown (the
/// document count, 200).
fn unigram(freq: usize, alpha: f64) -> f64 {
    // ARITH: float.
    (alpha + freq as f64) / (400.0 + alpha * 200.0)
}

/// How many documents hold `u5`.
fn u5() -> usize {
    (0..200usize).filter(|i| (7 * i) % 13 == 5).count()
}

/// `Math.exp` of the sum of the words' log10 scores, as stock scores a path.
fn path(words: &[f64]) -> f64 {
    words.iter().map(|w| w.log10()).sum::<f64>().exp()
}

fn real() -> f64 {
    f64::from(0.95_f32)
}

fn phrase(shard: &OpenShard<Emulator>, text: &str, options: &str) -> PhraseEntry {
    let body =
        format!(r#"{{"suggest":{{"s":{{"text":"{text}","phrase":{{"field":"x0",{options}}}}}}}}}"#);
    let hits = run_body(shard, &body).expect("searches");
    let [s] = hits.phrase.as_slice() else {
        panic!("one suggestion: {:?}", hits.phrase);
    };
    s.entries[0].clone()
}

const GEN: &str = r#""direct_generator":[{"field":"x0","min_word_length":1}]"#;

// AC-2
#[test]
fn a_misspelt_phrase_gets_the_best_corrections_of_its_words() {
    let shard = shard("phrase-run");
    let entry = phrase(&shard, "w1x u5", GEN);
    assert_eq!(
        (entry.text.as_str(), entry.offset, entry.length),
        ("w1x u5", 0, 6)
    );
    let third = f64::from(1.0_f32 - 1.0_f32 / 3.0_f32);
    let u = real() * unigram(u5(), 1.0);
    // The input phrase's own score is the cut-off: its first word is unknown
    // (one document's worth of smoothing) and gets the real-word likelihood.
    let cutoff = path(&[real() * unigram(0, 1.0), u]);
    assert_eq!(entry.cutoff, cutoff);
    // `w10` to `w14`: the shard keeps five, one edit each, in four documents;
    // `u5` is known so it is left as it is. Equal scores order the earlier
    // word first.
    let score = path(&[third * unigram(4, 1.0), u]) as f32;
    let expected: Vec<PhraseOption> = ["w10", "w11", "w12", "w13", "w14"]
        .iter()
        .map(|w| PhraseOption {
            text: format!("{w} u5"),
            highlighted: None,
            score,
        })
        .collect();
    assert_eq!(entry.options, expected);
}

// AC-2
#[test]
fn the_confidence_sets_the_cutoff_and_zero_keeps_the_input() {
    let shard = shard("phrase-confidence");
    // Twice the input phrase's score is more than any correction reaches.
    assert!(
        phrase(&shard, "w1x u5", &format!("{GEN},\"confidence\":2"))
            .options
            .is_empty()
    );
    // No confidence: no cut-off, so the phrase as written is an option too.
    let entry = phrase(
        &shard,
        "w1x u5",
        &format!("{GEN},\"confidence\":0,\"shard_size\":6"),
    );
    assert_eq!(entry.cutoff, f64::from_bits(1));
    assert_eq!(entry.options.len(), 6);
    assert!(entry.options.iter().any(|o| o.text == "w1x u5"));
    // A phrase that is right already has nothing to improve on.
    assert!(phrase(&shard, "w10 u5", GEN).options.is_empty());
}

// AC-2
#[test]
fn max_errors_bounds_the_words_that_change() {
    let shard = shard("phrase-errors");
    let words =
        |o: &PhraseEntry| -> Vec<String> { o.options.iter().map(|o| o.text.clone()).collect() };
    // Two unknown words; half of two words may change: one of them.
    let one = phrase(&shard, "w1x u55", GEN);
    assert!(!one.options.is_empty());
    for text in words(&one) {
        let [a, b] = text.split(' ').collect::<Vec<_>>()[..] else {
            panic!("{text}");
        };
        assert!(a == "w1x" || b == "u55", "{text}");
    }
    // A whole number lets both change.
    let both = phrase(
        &shard,
        "w1x u55",
        &format!("{GEN},\"max_errors\":2,\"size\":50,\"shard_size\":50"),
    );
    assert!(
        words(&both)
            .iter()
            .any(|t| t.starts_with("w1") && t.ends_with(" u5")),
        "{:?}",
        words(&both)
    );
}

// AC-3
#[test]
fn the_highlight_wraps_each_run_of_changed_words() {
    let shard = shard("phrase-highlight");
    let entry = phrase(
        &shard,
        "w1x u5",
        &format!(r#"{GEN},"highlight":{{"pre_tag":"<em>","post_tag":"</em>"}}"#),
    );
    assert_eq!(entry.options[0].text, "w10 u5");
    assert_eq!(
        entry.options[0].highlighted.as_deref(),
        Some("<em>w10</em> u5")
    );
}

// AC-2
#[test]
fn laplace_smoothing_scores_with_its_alpha() {
    let shard = shard("phrase-laplace");
    let entry = phrase(
        &shard,
        "w1x u5",
        &format!(r#"{GEN},"smoothing":{{"laplace":{{"alpha":0.1}}}}"#),
    );
    let third = f64::from(1.0_f32 - 1.0_f32 / 3.0_f32);
    let score = path(&[third * unigram(4, 0.1), real() * unigram(u5(), 0.1)]) as f32;
    assert_eq!(entry.options[0].score, score);
}

// AC-2
#[test]
fn a_text_of_the_token_limit_or_more_answers_nothing() {
    let shard = shard("phrase-limit");
    let entry = phrase(&shard, "w1x u5", &format!("{GEN},\"token_limit\":2"));
    assert!(entry.options.is_empty());
    assert_eq!(entry.cutoff, f64::from_bits(1));
    assert!(
        !phrase(&shard, "w1x u5", &format!("{GEN},\"token_limit\":3"))
            .options
            .is_empty()
    );
}

// AC-2
#[test]
fn a_generator_on_a_field_without_terms_answers_nothing() {
    let shard = shard("phrase-nogen");
    let entry = phrase(&shard, "w1x u5", r#""direct_generator":[{"field":"nope"}]"#);
    assert!(entry.options.is_empty());
}

// AC-3
#[test]
fn an_unmapped_field_is_refused_as_stock_refuses_it() {
    let shard = shard("phrase-unmapped");
    let body = r#"{"suggest":{"s":{"text":"a","phrase":{"field":"nope"}}}}"#;
    let Err(e) = run_body(&shard, body) else {
        panic!("answered");
    };
    assert!(
        format!("{e:?}").contains("no mapping found for field [nope]"),
        "{e:?}"
    );
}

// AC-5
#[test]
fn a_search_that_would_score_too_many_words_is_refused() {
    let shard = shard("phrase-paths");
    // Nine unknown words of six choices each, all of which may change.
    let text = ["w1x"; 9].join(" ");
    let body = format!(
        r#"{{"suggest":{{"s":{{"text":"{text}","phrase":{{"field":"x0","max_errors":9,{GEN}}}}}}}}}"#
    );
    let Err(e) = run_body(&shard, &body) else {
        panic!("answered");
    };
    assert!(
        format!("{e:?}").contains(
            "suggestion that scores more than [1000000] candidate words is not supported by this node yet"
        ),
        "{e:?}"
    );
}

// AC-5
#[test]
fn the_reservation_grows_with_the_text_and_the_shard_size() {
    let specs = |text: &str, size: usize| {
        let body = format!(
            r#"{{"suggest":{{"s":{{"text":"{text}","phrase":{{"field":"x0","shard_size":{size}}}}}}}}}"#
        );
        parse_chunks([body.as_bytes()])
            .expect("parses")
            .suggest
            .expect("given")
            .phrases
    };
    let small = reserved(&specs("ab", 5));
    let longer = reserved(&specs("ab cd ef gh", 5));
    let wider = reserved(&specs("ab", 50));
    assert!(small > 0);
    assert!(longer > small, "{longer} {small}");
    assert!(wider > small, "{wider} {small}");
}

// AC-2
#[test]
fn the_default_generator_leaves_a_word_under_four_letters_alone() {
    let shard = shard("phrase-default");
    // `w1x` has three letters: stock's default `min_word_length` is 4.
    let body = r#"{"suggest":{"s":{"text":"w1x u5","phrase":{"field":"x0"}}}}"#;
    let hits = run_body(&shard, body).expect("searches");
    assert!(hits.phrase[0].entries[0].options.is_empty());
}

// AC-2
#[test]
fn two_generators_on_one_field_merge_their_candidates_by_word() {
    let shard = shard("phrase-two");
    let two = r#""direct_generator":[{"field":"x0","min_word_length":1},{"field":"x0","min_word_length":1,"size":8}],"shard_size":8"#;
    let entry = phrase(&shard, "w1x u5", two);
    let mut texts: Vec<&str> = entry.options.iter().map(|o| o.text.as_str()).collect();
    let n = texts.len();
    texts.dedup();
    assert_eq!(texts.len(), n);
    assert_eq!(n, 8);
}

// AC-5
#[test]
fn the_score_budget_is_shared_by_a_requests_suggestions() {
    let shard = shard("phrase-shared");
    let text = ["w1x"; 7].join(" ");
    let one = |n: &str| {
        format!(r#""{n}":{{"text":"{text}","phrase":{{"field":"x0","max_errors":7,{GEN}}}}}"#)
    };
    // Each suggestion scores about 335,000 nodes (6^1 to 6^7).
    let two = format!(r#"{{"suggest":{{{},{}}}}}"#, one("a"), one("b"));
    assert!(run_body(&shard, &two).is_ok());
    let many = format!(
        r#"{{"suggest":{{{}}}}}"#,
        ["a", "b", "c", "d"].map(one).join(",")
    );
    assert!(run_body(&shard, &many).is_err());
}
