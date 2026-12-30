//! docs/specs/search-phrase-suggest: the `phrase` suggestion's body.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use crate::dsl::parse_chunks;
use crate::dsl::suggest::Suggest;

fn parsed(body: &str) -> Suggest {
    parse_chunks([body.as_bytes()])
        .expect("parses")
        .suggest
        .expect("given")
}

fn reason(body: &str) -> String {
    match parse_chunks([body.as_bytes()]) {
        Err(e) => e.into_failure().reason,
        Ok(s) => panic!("parsed {:?}", s.suggest),
    }
}

fn phrase_reason(inner: &str) -> String {
    reason(&format!(
        r#"{{"suggest":{{"s":{{"text":"x","phrase":{{{inner}}}}}}}}}"#
    ))
}

// AC-1
#[test]
fn a_phrase_suggestion_parses_with_stocks_defaults() {
    let s = parsed(r#"{"suggest":{"text":"global","a":{"phrase":{"field":"f"}}}}"#);
    assert!(s.terms.is_empty());
    assert_eq!(
        s.phrases,
        vec![PhraseSpec {
            name: "a".to_owned(),
            text: "global".to_owned(),
            field: "f".to_owned(),
            analyzer: None,
            size: 5,
            shard_size: 5,
            gram_size: 1,
            real_word_error_likelihood: 0.95,
            confidence: 1.0,
            max_errors: 0.5,
            separator: " ".to_owned(),
            force_unigrams: true,
            token_limit: 10,
            generators: Vec::new(),
            smoothing: Smoothing::Default,
            highlight: None,
        }]
    );
}

// AC-1
#[test]
fn every_option_is_read() {
    let s = parsed(
        r#"{"suggest":{"s":{"text":"own","phrase":{"field":"f","analyzer":"standard","size":2,
        "shard_size":7,"gram_size":3,"real_word_error_likelihood":0.5,"confidence":0.25,
        "max_errors":2,"separator":"_","force_unigrams":false,"token_limit":4,
        "direct_generator":[{"field":"g","size":3,"suggest_mode":"always","min_word_length":1,
        "sort":"frequency","accuracy":0.7,"string_distance":"levenshtein","max_edits":1,
        "max_inspections":6,"max_term_freq":2,"prefix_length":2,"min_doc_freq":0.5},{"field":"h"}],
        "smoothing":{"laplace":{"alpha":0.1}},
        "highlight":{"pre_tag":"<b>","post_tag":"</b>"}}}}}"#,
    );
    let p = &s.phrases[0];
    assert_eq!(
        (p.text.as_str(), p.analyzer.as_deref(), p.size, p.shard_size),
        ("own", Some("standard"), 2, 7)
    );
    assert_eq!(
        (
            p.gram_size,
            p.separator.as_str(),
            p.force_unigrams,
            p.token_limit
        ),
        (3, "_", false, 4)
    );
    assert_eq!(
        (p.real_word_error_likelihood, p.confidence, p.max_errors),
        (0.5, 0.25, 2.0)
    );
    assert_eq!(p.smoothing, Smoothing::Laplace(0.1));
    assert_eq!(p.highlight, Some(("<b>".to_owned(), "</b>".to_owned())));
    let [g, h] = p.generators.as_slice() else {
        panic!("two generators: {:?}", p.generators);
    };
    assert_eq!(
        (g.field.as_str(), g.size, g.mode, g.sort, g.max_edits),
        (
            "g",
            3,
            crate::dsl::suggest::Mode::Always,
            crate::dsl::suggest::SortBy::Frequency,
            1
        )
    );
    assert_eq!(
        (
            g.max_inspections,
            g.prefix_length,
            g.min_word_length,
            g.min_doc_freq
        ),
        (6, 2, 1, 0.5)
    );
    // A generator with nothing but a field has the term suggester's defaults.
    assert_eq!(
        (h.size, h.max_edits, h.min_word_length, h.prefix_length),
        (5, 2, 4, 1)
    );
}

// AC-1
#[test]
fn the_smoothing_models_read_their_parameters() {
    let model = |m: &str| {
        parsed(&format!(
            r#"{{"suggest":{{"s":{{"text":"x","phrase":{{"field":"f","smoothing":{m}}}}}}}}}"#
        ))
        .phrases[0]
            .smoothing
    };
    assert_eq!(
        model(r#"{"stupid_backoff":{}}"#),
        Smoothing::StupidBackoff(0.4)
    );
    assert_eq!(
        model(r#"{"stupid_backoff":{"discount":0.3}}"#),
        Smoothing::StupidBackoff(0.3)
    );
    assert_eq!(model(r#"{"laplace":{}}"#), Smoothing::Laplace(0.5));
    assert_eq!(
        model(r#"{"laplace":{"alpha":"2"}}"#),
        Smoothing::Laplace(2.0)
    );
}

// AC-1
#[test]
fn bad_options_fail_as_stock_fails() {
    assert_eq!(
        phrase_reason(r#""size":1"#),
        "the required field option [field] is missing"
    );
    assert_eq!(
        phrase_reason(r#""field":"f","max_errors":0"#),
        "max_error must be > 0.0"
    );
    assert_eq!(
        phrase_reason(r#""field":"f","real_word_error_likelihood":0"#),
        "real_word_error_likelihood must be > 0.0"
    );
    assert_eq!(
        phrase_reason(r#""field":"f","confidence":-1"#),
        "confidence must be >= 0.0"
    );
    assert_eq!(
        phrase_reason(r#""field":"f","gram_size":0"#),
        "gramSize must be >= 1"
    );
    assert_eq!(
        phrase_reason(r#""field":"f","token_limit":0"#),
        "token_limit must be >= 1"
    );
    assert_eq!(
        phrase_reason(r#""field":"f","size":0"#),
        "size must be positive"
    );
    assert_eq!(
        phrase_reason(r#""field":"""#),
        "suggestion field name is empty"
    );
    assert!(
        phrase_reason(r#""field":"f","bogus":1"#)
            .contains("suggester[phrase] doesn't support field [bogus]")
    );
    assert!(
        phrase_reason(r#""field":"f","direct_generator":[{"field":"g","nope":1}]"#)
            .contains("[direct_generator] unknown field [nope]")
    );
    assert_eq!(
        phrase_reason(r#""field":"f","highlight":{"pre_tag":"<b>"}"#),
        "Pre and post tag must both be null or both not be null."
    );
}

// AC-1
#[test]
fn what_is_not_served_is_refused_by_name() {
    let refused = |inner: &str| phrase_reason(inner);
    assert_eq!(
        refused(r#""field":"f","collate":{"query":{"source":{"match_all":{}}}}"#),
        "a phrase suggestion's [collate] is not supported by this node yet"
    );
    assert_eq!(
        refused(
            r#""field":"f","smoothing":{"linear_interpolation":{"trigram_lambda":0.3,"bigram_lambda":0.3,"unigram_lambda":0.4}}"#
        ),
        "the [linear_interpolation] smoothing is not supported by this node yet"
    );
    assert_eq!(
        refused(r#""field":"f","direct_generator":[{"field":"g","pre_filter":"standard"}]"#),
        "a direct generator's [pre_filter] is not supported by this node yet"
    );
    assert_eq!(
        refused(r#""field":"f","direct_generator":[{"field":"g","post_filter":"standard"}]"#),
        "a direct generator's [post_filter] is not supported by this node yet"
    );
}

/// Refusals of a malformed generator, smoothing, highlight or option, with
/// stock's texts (its doubled space in the array refusal included).
#[test]
fn a_malformed_generator_smoothing_or_option_is_refused() {
    for (inner, want) in [
        (r#""field":"f","confidence":"x""#, "For input string: \"x\""),
        (
            r#""field":"f","direct_generator":[{"field":"g","size":{}}]"#,
            "[direct_generator] failed to parse field [size]",
        ),
        (
            r#""field":"f","direct_generator":[{"size":2}]"#,
            "[direct_generator] failed to parse field [field]: the required field option [field] is missing",
        ),
        (
            r#""field":"f","direct_generator":[{"field":""}]"#,
            "generator field name is empty",
        ),
        (
            r#""field":"f","smoothing":{"linear_interpolation":{}}"#,
            "the [linear_interpolation] smoothing is not supported by this node yet",
        ),
        (
            r#""field":"f","smoothing":{"good_turing":{}}"#,
            "suggester[phrase] doesn't support object field [good_turing]",
        ),
        (
            r#""field":"f","smoothing":{"laplace":{"alpha":"y"}}"#,
            "For input string: \"y\"",
        ),
        (
            r#""field":"f","smoothing":{"laplace":1}"#,
            "[smoothing] unknown token [VALUE_NUMBER] after [laplace]",
        ),
        (
            r#""field":"f","highlight":{"bad":"x"}"#,
            "suggester[phrase][highlight] doesn't support field [bad]",
        ),
        (
            r#""field":"f","bogus":null"#,
            "suggester[phrase] doesn't support field [bogus]",
        ),
        (
            r#""field":"f","bogus":[1]"#,
            "suggester[phrase]  doesn't support array field [bogus]",
        ),
        (
            r#""field":"f","bogus":{}"#,
            "suggester[phrase]  doesn't support array field [bogus]",
        ),
        (
            r#""field":"f","collate":{}"#,
            "a phrase suggestion's [collate] is not supported by this node yet",
        ),
    ] {
        assert_eq!(phrase_reason(inner), want, "{inner}");
    }
}
