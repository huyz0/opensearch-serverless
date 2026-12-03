//! docs/specs/search-term-suggest: the `suggest` body.
//!
//! Tests; compiled only under `#[cfg(test)]` from the parent module.

use super::*;
use crate::dsl::parse_chunks;

fn parsed(body: &str) -> Vec<TermSpec> {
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

// AC-1
#[test]
fn a_term_suggestion_parses_with_stocks_defaults_and_options() {
    let specs = parsed(
        r#"{"suggest":{"text":"global","a":{"term":{"field":"f"}},
        "b":{"text":"own","term":{"field":"g","size":2,"shard_size":3,"sort":"frequency",
        "suggest_mode":"always","accuracy":0.7,"string_distance":"jaro_winkler","max_edits":1,
        "max_inspections":6,"max_term_freq":2,"prefix_length":2,"min_word_length":2,
        "min_doc_freq":0.5,"analyzer":"standard"}}}}"#,
    );
    assert_eq!(
        specs[0],
        TermSpec {
            name: "a".to_owned(),
            text: "global".to_owned(),
            field: "f".to_owned(),
            analyzer: None,
            size: 5,
            shard_size: 5,
            sort: SortBy::Score,
            mode: Mode::Missing,
            accuracy: 0.5,
            distance: Distance::Internal,
            max_edits: 2,
            max_inspections: 5,
            max_term_freq: 0.01,
            prefix_length: 1,
            min_word_length: 4,
            min_doc_freq: 0.0,
        }
    );
    let b = &specs[1];
    assert_eq!(
        (b.text.as_str(), b.size, b.shard_size, b.sort, b.mode),
        ("own", 2, 3, SortBy::Frequency, Mode::Always)
    );
    assert_eq!(
        (b.distance, b.max_edits, b.max_inspections, b.prefix_length),
        (Distance::JaroWinkler, 1, 6, 2)
    );
    assert_eq!(
        (
            b.accuracy,
            b.max_term_freq,
            b.min_word_length,
            b.min_doc_freq
        ),
        (0.7, 2.0, 2, 0.5)
    );
    assert_eq!(b.analyzer.as_deref(), Some("standard"));
    // The shard size is the size, at least 5.
    assert_eq!(
        parsed(r#"{"suggest":{"a":{"text":"x","term":{"field":"f","size":9}}}}"#)[0].shard_size,
        9
    );
}

// AC-1
#[test]
fn bad_options_fail_as_stock_fails() {
    let term = |opts: &str| {
        reason(&format!(
            r#"{{"suggest":{{"a":{{"text":"x","term":{{"field":"f",{opts}}}}}}}}}"#
        ))
    };
    assert_eq!(term(r#""size":0"#), "size must be positive");
    assert_eq!(term(r#""shard_size":-1"#), "shardSize must be positive");
    assert_eq!(
        term(r#""accuracy":1.5"#),
        "accuracy must be between 0 and 1"
    );
    assert_eq!(term(r#""max_edits":3"#), "maxEdits must be between 1 and 2");
    assert_eq!(
        term(r#""max_inspections":-1"#),
        "maxInspections must be positive"
    );
    assert_eq!(
        term(r#""max_term_freq":-1"#),
        "maxTermFreq must be positive"
    );
    assert_eq!(
        term(r#""max_term_freq":2.5"#),
        "if maxTermFreq is greater than 1, it must not be a fraction"
    );
    assert_eq!(
        term(r#""prefix_length":-1"#),
        "prefixLength must be positive"
    );
    assert_eq!(
        term(r#""min_word_length":0"#),
        "minWordLength must be greater or equal to 1"
    );
    assert_eq!(
        term(r#""min_doc_freq":1.5"#),
        "if minDocFreq is greater than 1, it must not be a fraction"
    );
    assert_eq!(
        term(r#""sort":"best""#),
        "No enum constant org.opensearch.search.suggest.SortBy.BEST"
    );
    assert_eq!(
        term(r#""suggest_mode":"often""#),
        "No enum constant org.opensearch.search.suggest.term.TermSuggestionBuilder.SuggestMode.OFTEN"
    );
    assert_eq!(
        term(r#""string_distance":"x""#),
        "Illegal distance option x"
    );
    assert_eq!(
        term(r#""nope":1"#),
        "suggester[term] doesn't support field [nope]"
    );
    assert_eq!(
        reason(r#"{"suggest":{"a":{"text":"x","term":{"size":1}}}}"#),
        "the required field option [field] is missing"
    );
    assert_eq!(
        reason(r#"{"suggest":{"a":{"term":{"field":"f"}}}}"#),
        "The required text option is missing"
    );
    assert_eq!(
        reason(r#"{"suggest":{"a":{"text":"x"}}}"#),
        "missing suggestion object"
    );
    assert_eq!(
        reason(r#"{"suggest":{"a":{"text":"x","size":1,"term":{"field":"f"}}}}"#),
        "suggestion does not support [size]"
    );
    assert_eq!(
        reason(r#"{"suggest":{"size":1}}"#),
        "[suggest] does not support [size]"
    );
    assert_eq!(
        reason(
            r#"{"suggest":{"a":{"text":"x","term":{"field":"f"}},"a":{"text":"y","term":{"field":"f"}}}}"#
        ),
        "already added another suggestion with name [a]"
    );
    // A duplicate that fails to parse reports its parse failure first.
    assert_eq!(
        reason(
            r#"{"suggest":{"a":{"text":"x","term":{"field":"f"}},"a":{"text":"y","term":{"size":0}}}}"#
        ),
        "size must be positive"
    );
    assert_eq!(term(r#""field":"""#), "suggestion field name is empty");
}

// AC-1
#[test]
fn nulls_read_as_stock_reads_them() {
    // A null is not a value: refused at the top and in `term`, read past
    // in a suggestion.
    assert_eq!(
        reason(r#"{"suggest":{"text":null,"a":{"text":"x","term":{"field":"f"}}}}"#),
        "unexpected token [VALUE_NULL] after [text]"
    );
    assert_eq!(
        reason(r#"{"suggest":{"a":{"text":"x","term":{"field":null}}}}"#),
        "suggester[term] parsing failed on [field]"
    );
    let specs = parsed(r#"{"suggest":{"text":"g","a":{"text":null,"term":{"field":"f"}}}}"#);
    assert_eq!(specs[0].text, "g");
    // Enum values are upper-cased as `toUpperCase(Locale.ROOT)` does.
    let specs =
        parsed(r#"{"suggest":{"a":{"text":"x","term":{"field":"f","suggest_mode":"miſſing"}}}}"#);
    assert_eq!(specs[0].mode, Mode::Missing);
    // An empty object is still a suggest section.
    assert!(parsed(r#"{"suggest":{}}"#).is_empty());
    assert!(
        parse_chunks([br#"{}"#.as_slice()])
            .expect("parses")
            .suggest
            .is_none()
    );
}

// AC-3
#[test]
fn other_suggesters_are_refused_as_not_served() {
    for body in [
        r#"{"suggest":{"a":{"text":"x","phrase":{"field":"f"}}}}"#,
        r#"{"suggest":{"a":{"prefix":"x","completion":{"field":"f"}}}}"#,
        r#"{"suggest":{"a":{"text":"x","completion":{"field":"f"}}}}"#,
    ] {
        assert!(
            reason(body).contains("not supported by this node yet"),
            "{body}"
        );
    }
    let unknown =
        match parse_chunks([br#"{"suggest":{"a":{"text":"x","fuzzy":{"field":"f"}}}}"#.as_slice()])
        {
            Err(e) => e.into_failure(),
            Ok(s) => panic!("parsed {:?}", s.suggest),
        };
    assert_eq!(unknown.kind, "named_object_not_found_exception");
    assert!(
        unknown.reason.ends_with("unknown field [fuzzy]"),
        "{}",
        unknown.reason
    );
    // A prefix of 0 walks every term of the shard.
    assert!(
        reason(r#"{"suggest":{"a":{"text":"x","term":{"field":"f","prefix_length":0}}}}"#)
            .contains("[prefix_length] of 0 is not supported by this node yet")
    );
}
