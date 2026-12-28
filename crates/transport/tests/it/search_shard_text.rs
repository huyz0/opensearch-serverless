//! The full-text and pattern queries of a forwarded shard search other than
//! `match` against the bytes OpenSearch 3.10.0 writes
//! (`fixtures/search-shard/java-text-queries-3.10.0.txt`, by
//! `TextQueryRecordings.java` beside it).

use oss_transport::actions::search_shard::*;
use oss_transport::stream::Input;

const RECORDED: &str =
    include_str!("../../../../fixtures/search-shard/java-text-queries-3.10.0.txt");
const LIMITS: Limits = Limits {
    depth: 16,
    clauses: 1_024,
};

fn recorded(name: &str) -> Vec<u8> {
    let hex = RECORDED
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .unwrap_or_else(|| panic!("no fixture {name}"));
    hex.as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect()
}

/// The recorded query read whole: its options, boost and name.
fn read(name: &str) -> (TextQuery, f32, Option<String>) {
    let bytes = recorded(name);
    let mut input = Input::new(&bytes);
    let node = read_query(&mut input, LIMITS).unwrap_or_else(|e| panic!("{name}: {e:?}"));
    assert!(input.rest().is_empty(), "{name}: bytes left");
    match node.query {
        Query::Text(t) => (*t, node.boost, node.name),
        other => panic!("{name}: {other:?}"),
    }
}

fn s(text: &str) -> Param {
    Param::Str(text.into())
}

fn text(v: &str) -> Param {
    Param::Value(Value::Str(v.into()))
}

fn query(kind: &'static str, field: Option<&str>, params: Vec<(&'static str, Param)>) -> TextQuery {
    TextQuery {
        kind,
        field: field.map(str::to_owned),
        params,
    }
}

#[test]
fn match_phrase_reads_its_slop_zero_terms_and_analyzer() {
    assert_eq!(
        read("match_phrase.default"),
        (
            query(
                "match_phrase",
                Some("title"),
                vec![("query", text("quick fox"))]
            ),
            1.0,
            None
        )
    );
    assert_eq!(
        read("match_phrase.options"),
        (
            query(
                "match_phrase",
                Some("title"),
                vec![
                    ("query", text("quick fox")),
                    ("slop", Param::Int(2)),
                    ("zero_terms_query", s("all")),
                    ("analyzer", s("standard")),
                ]
            ),
            2.0,
            Some("p".into())
        )
    );
}

#[test]
fn multi_match_reads_its_fields_type_and_options() {
    let fields = |list: &[(&str, f32)]| {
        Param::Fields(list.iter().map(|(f, b)| ((*f).to_owned(), *b)).collect())
    };
    assert_eq!(
        read("multi_match.default").0,
        query(
            "multi_match",
            None,
            vec![
                ("query", text("quick fox")),
                ("fields", fields(&[("body", 1.0), ("title", 1.0)])),
            ]
        )
    );
    assert_eq!(
        read("multi_match.options").0,
        query(
            "multi_match",
            None,
            vec![
                ("query", text("quick fox")),
                ("fields", fields(&[("body", 1.0), ("title", 2.0)])),
                ("type", s("most_fields")),
                ("operator", s("and")),
                ("fuzziness", s("1")),
                ("prefix_length", Param::Int(1)),
                ("max_expansions", Param::Int(10)),
                ("minimum_should_match", s("2")),
                ("tie_breaker", Param::Float(0.3)),
                ("lenient", Param::Bool(true)),
                ("zero_terms_query", s("all")),
                ("fuzzy_transpositions", Param::Bool(false)),
            ]
        )
    );
    assert_eq!(
        read("multi_match.phrase").0,
        query(
            "multi_match",
            None,
            vec![
                ("query", text("quick fox")),
                ("fields", fields(&[("title", 1.0)])),
                ("type", s("phrase")),
                ("slop", Param::Int(1)),
            ]
        )
    );
}

#[test]
fn query_string_reads_only_what_is_not_at_its_default() {
    assert_eq!(
        read("query_string.default").0,
        query(
            "query_string",
            None,
            vec![("query", s("title:quick AND fox"))]
        )
    );
    assert_eq!(
        read("query_string.options").0,
        query(
            "query_string",
            None,
            vec![
                ("query", s("quick fox")),
                ("default_field", s("title")),
                ("fields", Param::Fields(vec![("body".into(), 3.0)])),
                ("default_operator", s("and")),
                ("allow_leading_wildcard", Param::Bool(false)),
                ("analyze_wildcard", Param::Bool(true)),
                ("fuzziness", s("2")),
                ("phrase_slop", Param::Int(1)),
                ("minimum_should_match", s("1")),
                ("lenient", Param::Bool(true)),
                ("time_zone", s("UTC")),
                ("escape", Param::Bool(true)),
            ]
        )
    );
}

#[test]
fn simple_query_string_reads_its_flags_and_a_lenient_that_was_set() {
    assert_eq!(
        read("simple_query_string.default").0,
        query(
            "simple_query_string",
            None,
            vec![("query", s("quick + fox"))]
        )
    );
    assert_eq!(
        read("simple_query_string.options").0,
        query(
            "simple_query_string",
            None,
            vec![
                ("query", s("quick fox")),
                ("fields", Param::Fields(vec![("title".into(), 2.0)])),
                ("flags", Param::Int(17)),
                ("default_operator", s("and")),
                ("lenient", Param::Bool(true)),
                ("analyze_wildcard", Param::Bool(true)),
                ("minimum_should_match", s("1")),
                ("fuzzy_prefix_length", Param::Int(1)),
            ]
        )
    );
}

#[test]
fn prefix_and_wildcard_read_their_pattern_rewrite_and_case() {
    assert_eq!(
        read("prefix.default"),
        (
            query("prefix", Some("category"), vec![("value", s("cat-0"))]),
            1.0,
            None
        )
    );
    assert_eq!(
        read("prefix.options"),
        (
            query(
                "prefix",
                Some("category"),
                vec![
                    ("value", s("CAT-0")),
                    ("rewrite", s("constant_score")),
                    ("case_insensitive", Param::Bool(true)),
                ]
            ),
            3.0,
            None
        )
    );
    assert_eq!(
        read("wildcard.default").0,
        query("wildcard", Some("category"), vec![("value", s("cat-?1*"))])
    );
    assert_eq!(
        read("wildcard.options"),
        (
            query(
                "wildcard",
                Some("category"),
                vec![
                    ("value", s("CAT-*")),
                    ("case_insensitive", Param::Bool(true))
                ]
            ),
            1.0,
            Some("w".into())
        )
    );
}

#[test]
fn no_prefix_of_a_recording_reads() {
    for line in RECORDED.lines() {
        let name = line.split(' ').next().unwrap();
        let bytes = recorded(name);
        for end in 0..bytes.len() {
            assert!(
                read_query(&mut Input::new(&bytes[..end]), LIMITS).is_err(),
                "{name} prefix {end}"
            );
        }
    }
}
