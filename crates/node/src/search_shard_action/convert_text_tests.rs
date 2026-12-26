//! The recorded full-text and pattern queries as the reader runs them.

use oss_transport::actions::search_shard::{Bounds, Request};

use super::convert::{ConvertError, search_source};

const FIXTURES: &str = include_str!("../../../../fixtures/search-shard/java-3.10.0.txt");

/// The recorded `request.match_all` source.
fn read(name: &str) -> oss_transport::actions::search_shard::Source {
    let hex = FIXTURES
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .expect("a fixture");
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect();
    Request::read(&bytes, &Bounds::DEFAULT)
        .expect("a request")
        .source
}

/// A source whose query is the recorded `match` query `name`
/// (`fixtures/search-shard/java-match-3.10.0.txt`).
fn matching(name: &str) -> Result<oss_reader::dsl::SearchSource, ConvertError> {
    const MATCHES: &str = include_str!("../../../../fixtures/search-shard/java-match-3.10.0.txt");
    let hex = MATCHES
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .expect("a fixture");
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect();
    let query = oss_transport::actions::search_shard::read_query(
        &mut oss_transport::stream::Input::new(&bytes),
        Bounds::DEFAULT.query,
    )
    .expect("a match query");
    let mut source = read("request.match_all");
    source.query = Some(query);
    search_source(&source)
}

#[test]
fn a_forwarded_match_becomes_the_match_the_reader_runs() {
    use oss_reader::dsl::{Operator, Query, Value};
    let plain = matching("match.default").expect("a source").query;
    assert_eq!(
        plain,
        Some(Query::Match {
            field: "title".into(),
            query: Value::Str("quick fox".into()),
            operator: Operator::Or,
            minimum_should_match: None,
            zero_terms_all: false,
            boost: 1.0,
        })
    );
    let Some(Query::Named(named)) = matching("match.options").expect("a source").query else {
        panic!("the match keeps its _name");
    };
    assert_eq!(named.name, "q1");
    assert_eq!(
        named.query,
        Query::Match {
            field: "title".into(),
            query: Value::Str("quick fox".into()),
            operator: Operator::And,
            minimum_should_match: Some("75%".into()),
            zero_terms_all: true,
            boost: 2.5,
        }
    );
    let number = matching("match.long").expect("a source").query;
    assert!(
        matches!(&number, Some(Query::Match { field, query: Value::Number(n), .. }) if field == "price" && n == "42"),
        "{number:?}"
    );
    // Fuzziness and lenient make the reader's fuzzy match.
    let fuzzy = matching("match.fuzzy").expect("a source").query;
    assert!(matches!(fuzzy, Some(Query::More(_))), "{fuzzy:?}");
}

/// A source whose query is the recorded query `name`
/// (`fixtures/search-shard/java-text-queries-3.10.0.txt`).
fn text_query(name: &str) -> Result<oss_reader::dsl::SearchSource, ConvertError> {
    const TEXT: &str =
        include_str!("../../../../fixtures/search-shard/java-text-queries-3.10.0.txt");
    let hex = TEXT
        .lines()
        .find_map(|l| l.strip_prefix(name).and_then(|r| r.strip_prefix(' ')))
        .expect("a fixture");
    let bytes: Vec<u8> = hex
        .as_bytes()
        .chunks(2)
        .map(|p| u8::from_str_radix(std::str::from_utf8(p).expect("ascii"), 16).expect("hex"))
        .collect();
    let query = oss_transport::actions::search_shard::read_query(
        &mut oss_transport::stream::Input::new(&bytes),
        Bounds::DEFAULT.query,
    )
    .expect("a query");
    let mut source = read("request.match_all");
    source.query = Some(query);
    search_source(&source)
}

#[test]
fn every_recorded_full_text_and_pattern_query_becomes_one_the_reader_parses() {
    use oss_reader::dsl::Query;
    for name in [
        "match_phrase.default",
        "match_phrase.options",
        "multi_match.default",
        "multi_match.options",
        "multi_match.phrase",
        "query_string.default",
        "query_string.options",
        "simple_query_string.default",
        "prefix.default",
        "wildcard.default",
        "wildcard.options",
    ] {
        match text_query(name) {
            Ok(source) => assert!(
                !matches!(source.query, None | Some(Query::MatchAll { .. })),
                "{name}: {:?}",
                source.query
            ),
            Err(e) => panic!("{name}: {e}"),
        }
    }
    // What the reader does not run of a query is refused as the same
    // query's JSON is, by name.
    for (name, option) in [
        ("simple_query_string.options", "[analyze_wildcard]"),
        ("prefix.options", "[rewrite]"),
    ] {
        let refused = text_query(name).unwrap_err().to_string();
        assert!(refused.contains(option), "{name}: {refused}");
    }
}
