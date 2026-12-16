//! A synonym filter reads its rules through the analyzer it sits in, as
//! OpenSearch does. Compiled only under `#[cfg(test)]`.

use super::tests::{error, terms};
use super::tests_components::chain;

fn syn(rules: &[&str]) -> Vec<(&'static str, Vec<String>)> {
    vec![
        ("index.analysis.filter.syn.type", vec!["synonym".to_owned()]),
        (
            "index.analysis.filter.syn.synonyms",
            rules.iter().map(|r| (*r).to_owned()).collect(),
        ),
    ]
}

fn registry(filters: &[&str], rules: &[&str], extra: &[(&str, &[&str])]) -> super::Registry {
    let owned = syn(rules);
    let mut defs: Vec<(&str, &[&str])> = Vec::new();
    let keep: Vec<Vec<&str>> = owned
        .iter()
        .map(|(_, v)| v.iter().map(String::as_str).collect())
        .collect();
    for ((k, _), v) in owned.iter().zip(&keep) {
        defs.push((k, v.as_slice()));
    }
    defs.extend_from_slice(extra);
    chain(filters, &defs)
}

// AC-11
#[test]
fn the_rules_are_read_through_the_filters_before_the_synonym_filter() {
    // asciifolding folds the rule's key as it folds the text.
    let r = registry(&["asciifolding", "syn"], &["café, tea"], &[]);
    assert!(terms(&r, "a", "café").contains(&"tea".to_owned()));
    // A stemmer stems the rule's key.
    let r = registry(&["stemmer", "syn"], &["running, jog"], &[]);
    assert!(terms(&r, "a", "runs").contains(&"jog".to_owned()));
    // A `synonym` filter before it reads as nothing.
    let r = registry(&["syn", "syn"], &["a, b"], &[]);
    assert!(terms(&r, "a", "a").contains(&"b".to_owned()));
    // A `synonym_graph` before it is applied: its output stacks tokens, which
    // a rule cannot hold, so the create is refused as OpenSearch refuses it.
    let e = error(&[
        ("index.analysis.analyzer.a.tokenizer", &["standard"]),
        ("index.analysis.analyzer.a.filter", &["g", "syn"]),
        ("index.analysis.filter.g.type", &["synonym_graph"]),
        ("index.analysis.filter.g.synonyms", &["a, b"]),
        ("index.analysis.filter.syn.type", &["synonym"]),
        ("index.analysis.filter.syn.synonyms", &["a, c"]),
    ]);
    assert!(!e.is_empty());
    // asciifolding that keeps the original folds the rule's key alone.
    let r = registry(
        &["fold", "syn"],
        &["café, tea"],
        &[
            ("index.analysis.filter.fold.type", &["asciifolding"]),
            ("index.analysis.filter.fold.preserve_original", &["true"]),
        ],
    );
    assert!(terms(&r, "a", "café").contains(&"tea".to_owned()));
}

// AC-11
#[test]
fn the_rules_are_read_through_the_char_filters_and_the_tokenizer_of_the_analyzer() {
    let r = registry(
        &["syn"],
        &["<b>big</b>, large"],
        &[("index.analysis.analyzer.a.char_filter", &["html_strip"])],
    );
    assert!(terms(&r, "a", "big").contains(&"large".to_owned()));
    // A tokenizer with a parameter reads the rules too.
    let r = registry(
        &["syn"],
        &["quick, fast"],
        &[
            ("index.analysis.analyzer.a.tokenizer", &["t"]),
            ("index.analysis.tokenizer.t.type", &["standard"]),
            ("index.analysis.tokenizer.t.max_token_length", &["3"]),
        ],
    );
    // The rule's `quick` is cut as the text's is, so the text still matches it.
    assert!(terms(&r, "a", "quick").contains(&"fas".to_owned()));
}

// AC-11
#[test]
fn a_filter_opensearch_cannot_read_synonyms_through_is_refused() {
    for filter in ["word_delimiter_graph", "ngram", "edge_ngram", "shingle"] {
        let e = error(&[
            ("index.analysis.analyzer.a.tokenizer", &["standard"]),
            ("index.analysis.analyzer.a.filter", &["x", "syn"]),
            ("index.analysis.filter.x.type", &[filter]),
            ("index.analysis.filter.syn.type", &["synonym"]),
            ("index.analysis.filter.syn.synonyms", &["a, b"]),
        ]);
        assert!(
            e.contains("cannot be used to parse synonyms"),
            "{filter}: {e}"
        );
    }
}

// AC-11
#[test]
fn the_filter_type_decides_between_the_stacked_and_the_graph_form() {
    let of = |ty: &str| {
        let r = registry(
            &["syn"],
            &["a, b c"],
            &[("index.analysis.filter.syn.type", &[ty])],
        );
        terms(&r, "a", "a x")
    };
    // The plain filter stacks the outputs on the input; the graph filter
    // spreads a multi-word output over the positions it spans.
    assert_eq!(of("synonym"), ["a", "b", "x", "c"]);
    assert_eq!(of("synonym_graph"), ["b", "a", "c", "x"]);
}
