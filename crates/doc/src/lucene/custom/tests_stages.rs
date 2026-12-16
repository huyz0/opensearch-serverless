use super::tests::{settings, terms};
use super::*;

fn registry() -> Registry {
    Registry::from_settings(&settings(&[
        ("index.analysis.analyzer.my.tokenizer", &["whitespace"]),
        ("index.analysis.analyzer.my.char_filter", &["html_strip"]),
        (
            "index.analysis.analyzer.my.filter",
            &["lowercase", "my_stop", "stemmer"],
        ),
        ("index.analysis.filter.my_stop.type", &["stop"]),
        ("index.analysis.filter.my_stop.stopwords", &["the"]),
        ("index.analysis.analyzer.other.tokenizer", &["standard"]),
    ]))
    .expect("built")
}

#[test]
fn an_analyzer_is_cut_into_the_parts_it_lists() {
    let staged = registry().staged("my").expect("defined");
    assert_eq!(staged.char_filters[0].name, "html_strip");
    assert_eq!(staged.tokenizer.name, "whitespace");
    let names: Vec<_> = staged.filters.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["lowercase", "my_stop", "stemmer"]);
    assert_eq!(staged.filters[1].ty, "stop");
    assert!(registry().staged("missing").is_none());
}

#[test]
fn each_stage_is_the_analyzer_up_to_that_part() {
    let staged = registry().staged("my").expect("defined");
    let text = "<b>The Running</b> dogs";
    let after =
        |a: Analyzer| -> Vec<String> { a.analyze(text).into_iter().map(|t| t.term).collect() };
    assert_eq!(
        after(staged.text_after(0).expect("stage")),
        ["<b>The Running</b> dogs"]
    );
    assert_eq!(
        after(staged.text_after(1).expect("stage")),
        ["The Running dogs"]
    );
    assert_eq!(
        after(staged.tokens_after(0).expect("stage")),
        ["The", "Running", "dogs"]
    );
    assert_eq!(
        after(staged.tokens_after(1).expect("stage")),
        ["the", "running", "dogs"]
    );
    assert_eq!(
        after(staged.tokens_after(2).expect("stage")),
        ["running", "dogs"]
    );
    assert_eq!(
        after(staged.tokens_after(3).expect("stage")),
        terms(&registry(), "my", text)
    );
}

#[test]
fn only_the_stages_with_a_keyword_aware_filter_mark_keywords() {
    let staged = registry().staged("my").expect("defined");
    assert!(!staged.marks_keywords(2));
    assert!(staged.marks_keywords(3));
}

#[test]
fn an_inline_chain_names_its_definitions_anonymous() {
    let tokenizer = Component::Name("standard".to_owned());
    let defined = Component::Definition(vec![("type".to_owned(), vec!["stop".to_owned()])]);
    let staged = staged_inline(
        Some(&tokenizer),
        &[],
        &[Component::Name("lowercase".to_owned()), defined],
    )
    .expect("built");
    assert_eq!(staged.tokenizer.name, "standard");
    assert_eq!(staged.filters[0].name, "lowercase");
    assert_eq!(staged.filters[1].name, "_anonymous_tokenfilter");
    assert_eq!(staged.filters[1].ty, "stop");
    assert!(staged_inline(None, &[], &[]).is_err());
}

#[test]
fn a_normalizer_is_cut_into_a_keyword_tokenizer_and_the_parts_it_lists() {
    let r = Registry::from_settings(&settings(&[
        ("index.analysis.normalizer.fold.char_filter", &["amp"]),
        (
            "index.analysis.normalizer.fold.filter",
            &["lowercase", "asciifolding"],
        ),
        ("index.analysis.char_filter.amp.type", &["mapping"]),
        ("index.analysis.char_filter.amp.mappings", &["& => and"]),
        ("index.analysis.analyzer.my.tokenizer", &["whitespace"]),
    ]))
    .expect("built");
    let staged = r.staged_normalizer("fold").expect("defined");
    assert_eq!(staged.char_filters[0].name, "amp");
    assert_eq!(staged.tokenizer.name, "keyword");
    let names: Vec<_> = staged.filters.iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["lowercase", "asciifolding"]);
    let after = |a: Analyzer| -> Vec<String> {
        a.analyze("Café & Bar")
            .into_iter()
            .map(|t| t.term)
            .collect()
    };
    assert_eq!(
        after(staged.tokens_after(1).expect("stage")),
        ["café and bar"]
    );
    assert_eq!(
        after(staged.tokens_after(2).expect("stage")),
        ["cafe and bar"]
    );
    // An analyzer is not a normalizer, nor the reverse.
    assert!(r.staged_normalizer("my").is_none());
    assert!(r.staged("fold").is_none());
    assert!(r.staged_normalizer("missing").is_none());
}
