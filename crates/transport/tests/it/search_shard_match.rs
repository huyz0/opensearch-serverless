//! The `match` query of a forwarded shard search against the bytes
//! OpenSearch 3.10.0 writes (`fixtures/search-shard/java-match-3.10.0.txt`,
//! by `MatchRecordings.java` beside it).

use oss_transport::actions::search_shard::*;
use oss_transport::stream::Input;

const RECORDED: &str = include_str!("../../../../fixtures/search-shard/java-match-3.10.0.txt");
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

/// The recorded query read whole: nothing of it is left.
fn read(name: &str) -> Result<Node, Refusal> {
    let bytes = recorded(name);
    let mut input = Input::new(&bytes);
    let node = read_query(&mut input, LIMITS)?;
    assert!(input.rest().is_empty(), "{name}: bytes left");
    Ok(node)
}

fn matched(name: &str) -> (Match, f32, Option<String>) {
    let node = read(name).unwrap();
    match node.query {
        Query::Match(m) => (*m, node.boost, node.name),
        other => panic!("{name}: {other:?}"),
    }
}

fn plain(field: &str, query: Value) -> Match {
    Match {
        field: field.into(),
        query,
        and: false,
        prefix_length: 0,
        max_expansions: 50,
        fuzzy_transpositions: true,
        lenient: false,
        zero_terms_all: false,
        analyzer: None,
        minimum_should_match: None,
        fuzziness: None,
    }
}

#[test]
fn a_default_match_reads_as_its_text_and_field() {
    assert_eq!(
        matched("match.default"),
        (plain("title", Value::Str("quick fox".into())), 1.0, None)
    );
    assert_eq!(
        matched("match.long"),
        (plain("price", Value::Long(42)), 1.0, None)
    );
}

#[test]
fn every_option_a_rust_node_runs_reads_as_java_set_it() {
    let mut options = plain("title", Value::Str("quick fox".into()));
    options.and = true;
    options.zero_terms_all = true;
    options.analyzer = Some("standard".into());
    options.minimum_should_match = Some("75%".into());
    assert_eq!(matched("match.options"), (options, 2.5, Some("q1".into())));
    let mut fuzzy = plain("title", Value::Str("quick".into()));
    fuzzy.fuzziness = Some("AUTO".into());
    fuzzy.prefix_length = 1;
    fuzzy.max_expansions = 10;
    fuzzy.fuzzy_transpositions = false;
    fuzzy.lenient = true;
    assert_eq!(matched("match.fuzzy"), (fuzzy, 1.0, None));
}

#[test]
fn an_option_a_rust_node_does_not_run_is_refused_by_name() {
    for (name, part) in [
        ("match.fuzzy_rewrite", "match fuzzy_rewrite"),
        ("match.cutoff", "match cutoff_frequency"),
        (
            "match.no_synonym_phrase",
            "match auto_generate_synonyms_phrase_query false",
        ),
        ("match.zero_terms_null", "match zero_terms_query null"),
        (
            "match.fuzzy_custom_auto",
            "match fuzziness AUTO with distances",
        ),
    ] {
        assert_eq!(read(name), Err(Refusal::Unsupported(part)), "{name}");
    }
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
