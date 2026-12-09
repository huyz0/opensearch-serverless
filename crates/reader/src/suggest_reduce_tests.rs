//! docs/specs/search-term-suggest: the shards' suggestions reduced and written.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;

fn option(text: &str, score: f32, freq: i32) -> TermOption {
    TermOption {
        text: text.to_owned(),
        score,
        freq,
    }
}

fn shard(sort: SortBy, size: usize, options: Vec<TermOption>) -> Vec<TermSuggestion> {
    vec![TermSuggestion {
        name: "s".to_owned(),
        size,
        sort,
        entries: vec![TermEntry {
            text: "wrld".to_owned(),
            offset: 6,
            length: 4,
            options,
        }],
    }]
}

fn written(s: &[TermSuggestion], typed: bool) -> String {
    let mut out = Vec::new();
    write(&mut out, s, &[], typed).expect("writes");
    String::from_utf8(out).expect("utf-8")
}

// AC-4
#[test]
fn the_shards_options_merge_by_term_and_are_cut_to_the_size() {
    let a = shard(
        SortBy::Score,
        2,
        vec![option("world", 0.75, 3), option("word", 0.75, 1)],
    );
    let b = shard(
        SortBy::Score,
        2,
        vec![option("word", 0.5, 4), option("wild", 0.5, 9)],
    );
    let reduced = reduce(vec![a, b]).expect("reduces");
    // `word`: the best score, the frequencies summed; then by score,
    // frequency and term.
    assert_eq!(
        reduced[0].entries[0].options,
        vec![
            option("word", 0.75, 5),
            option("world", 0.75, 3),
            option("wild", 0.5, 9)
        ]
    );
    assert_eq!(
        written(&reduced, false),
        concat!(
            r#","suggest":{"s":[{"text":"wrld","offset":6,"length":4,"options":["#,
            r#"{"text":"word","score":0.75,"freq":5},{"text":"world","score":0.75,"freq":3}]}]}"#
        )
    );
    assert!(written(&reduced, true).starts_with(r#","suggest":{"term#s":["#));
    assert_eq!(written(&[], false), "");
}

// AC-4
#[test]
fn by_frequency_the_most_frequent_comes_first_and_one_shard_keeps_its_order() {
    let a = shard(SortBy::Frequency, 5, vec![option("aa", 0.9, 1)]);
    let b = shard(SortBy::Frequency, 5, vec![option("bb", 0.5, 2)]);
    let reduced = reduce(vec![a.clone(), b]).expect("reduces");
    let texts: Vec<&str> = reduced[0].entries[0]
        .options
        .iter()
        .map(|o| o.text.as_str())
        .collect();
    assert_eq!(texts, ["bb", "aa"]);
    assert_eq!(reduce(vec![a.clone()]).expect("one"), a);
    assert!(reduce(Vec::new()).expect("none").is_empty());
}

// AC-4
#[test]
fn shards_that_analysed_the_text_apart_fail_as_stock_fails() {
    let a = shard(SortBy::Score, 5, Vec::new());
    let mut b = a.clone();
    b[0].entries[0].text = "other".to_owned();
    let e = reduce(vec![a.clone(), b]).expect_err("text differs");
    assert!(
        e.contains("different text actual [other] expected [wrld]"),
        "{e}"
    );
    let mut c = a.clone();
    c[0].entries.clear();
    let e = reduce(vec![a, c]).expect_err("count differs");
    assert!(e.contains("different sizes actual [0] expected [1]"), "{e}");
}

// AC-4
#[test]
fn suggestions_are_written_by_name_and_ties_order_by_utf8() {
    let mut b = shard(SortBy::Score, 5, Vec::new());
    b[0].name = "b".to_owned();
    let mut a = shard(SortBy::Score, 5, Vec::new());
    a[0].name = "a".to_owned();
    let both = [b, a].concat();
    let text = written(&both, false);
    let at = |name: &str| text.find(&format!(r#""{name}":["#)).expect(name);
    assert!(at("a") < at("b"), "{text}");
    // U+FF61 sorts before U+1D400 in UTF-8; in UTF-16 the surrogate comes first.
    let x = shard(SortBy::Score, 5, vec![option("\u{1D400}", 0.5, 1)]);
    let y = shard(SortBy::Score, 5, vec![option("\u{FF61}", 0.5, 1)]);
    let reduced = reduce(vec![x, y]).expect("reduces");
    let texts: Vec<&str> = reduced[0].entries[0]
        .options
        .iter()
        .map(|o| o.text.as_str())
        .collect();
    assert_eq!(texts, ["\u{FF61}", "\u{1D400}"]);
    // An equal score orders by frequency before the term.
    let p = shard(SortBy::Score, 5, vec![option("aa", 0.5, 1)]);
    let q = shard(SortBy::Score, 5, vec![option("bb", 0.5, 2)]);
    let reduced = reduce(vec![p, q]).expect("reduces");
    assert_eq!(reduced[0].entries[0].options[0].text, "bb");
}
