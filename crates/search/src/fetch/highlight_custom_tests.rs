//! Highlighting through the analyzers and normalizers an index defines.
//! Compiled only under `#[cfg(test)]`.

use std::sync::Arc;

use oss_doc::lucene::custom::Registry;

use super::*;

fn registry() -> Defined {
    let s = |k: &str, v: &str| (k.to_owned(), vec![v.to_owned()]);
    Defined(Some(Arc::new(
        Registry::from_settings(&[
            s("index.analysis.analyzer.folding.tokenizer", "whitespace"),
            s("index.analysis.analyzer.folding.filter", "lowercase"),
            s("index.analysis.normalizer.fold.filter", "lowercase"),
        ])
        .expect("registry"),
    )))
}

fn plan_over(mapping: &str, pins: &[&str], fields: &str) -> Result<Option<Plan>, String> {
    let pins: Vec<String> = pins.iter().map(|p| (*p).to_owned()).collect();
    let mapping = Mapping::from_json_pinned(mapping, &pins).expect("mapping");
    let mut query = BooleanQuery::default();
    query.should.push(Clause::Term(TermQuery::new("t", "fox")));
    let spec = parse(fields).expect("parses");
    plan(&spec, (&mapping, &registry()), &query).map_err(|e| e.failure.reason)
}

#[test]
fn a_field_with_an_index_analyzer_is_planned_with_it() {
    let p = plan_over(
        r#"{"properties":{"t":{"type":"text","analyzer":"folding"}}}"#,
        &["folding"],
        r#"{"fields":{"t":{}}}"#,
    )
    .expect("plans")
    .expect("some");
    let custom = p.fields[0].custom.as_ref().expect("custom");
    assert!(!custom.normalizer);
    assert!(custom.analyzer().is_some());
    assert!(!p.fields[0].keyword);
    Highlighters::new(&p).expect("builds");
}

#[test]
fn a_normalised_keyword_is_planned_as_a_keyword_with_its_normalizer() {
    let p = plan_over(
        r#"{"properties":{"t":{"type":"keyword","normalizer":"fold"}}}"#,
        &["normalizer/fold"],
        r#"{"fields":{"t":{}}}"#,
    )
    .expect("plans")
    .expect("some");
    let custom = p.fields[0].custom.as_ref().expect("custom");
    assert!(custom.normalizer);
    assert!(custom.analyzer().is_some());
    assert!(p.fields[0].keyword);
    Highlighters::new(&p).expect("builds");
}

#[test]
fn an_analyzer_the_index_does_not_define_is_still_refused() {
    let e = plan_over(
        r#"{"properties":{"t":{"type":"text","analyzer":"other"}}}"#,
        &["other"],
        r#"{"fields":{"t":{}}}"#,
    )
    .expect_err("refused");
    assert!(e.contains("pins an analyzer"), "{e}");
}

#[test]
fn a_field_read_by_two_analyzers_is_refused_by_name_and_skipped_by_pattern() {
    let mapping = r#"{"properties":{"t":{"type":"text","analyzer":"folding","search_analyzer":"standard"},"u":{"type":"text"}}}"#;
    let e = plan_over(mapping, &["folding"], r#"{"fields":{"t":{}}}"#).expect_err("refused");
    assert!(e.contains("another analyzer"), "{e}");
    let p = plan_over(mapping, &["folding"], r#"{"fields":{"*":{}}}"#)
        .expect("plans")
        .expect("some");
    assert_eq!(names(&p), [("u", false)]);
}
