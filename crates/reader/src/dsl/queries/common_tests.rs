//! Tests of the `common` query; compiled only under `#[cfg(test)]`.

// ARITH: test arithmetic on small values; an overflow panics in the test
// build, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc as StdArc;

use lucene_analysis::Analyzer;
use lucene_search::extended_query::ExtendedQuery;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_ext::analyzer::Token;
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, doc_words};

use super::*;
use crate::dsl::{Query, parse_chunks};
use crate::mapping::Mapping;
use crate::pinned::PinnedTokens;
use crate::search::{Hits, search};
use crate::{OpenShard, open_shard};

fn parsed(body: &str) -> Result<More, Failure> {
    match parse_chunks([format!(r#"{{"query":{{"common":{body}}}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => Ok(*m),
            Some(Query::Named(n)) => match n.query {
                Query::More(m) => Ok(*m),
                other => panic!("parsed {other:?}"),
            },
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn common(body: &str) -> (Common, f32) {
    match parsed(body) {
        Ok(More::Common(q, boost)) => (*q, boost),
        other => panic!("{body}: {other:?}"),
    }
}

fn refused(body: &str) -> Failure {
    match parsed(body) {
        Err(f) => f,
        Ok(m) => panic!("{body}: parsed {m:?}"),
    }
}

#[test]
fn the_query_is_read_with_opensearch_s_defaults() {
    let (q, boost) = common(r#"{"body":"the quick fox"}"#);
    assert_eq!(boost, 1.0);
    assert_eq!(
        q,
        Common {
            field: "body".to_owned(),
            text: "the quick fox".to_owned(),
            analyzer: None,
            low_freq_minimum_should_match: None,
            high_freq_minimum_should_match: None,
            high_freq_operator: Operator::Or,
            low_freq_operator: Operator::Or,
            cutoff_frequency: 0.01,
        }
    );
    let (q, boost) = common(
        r#"{"body":{"query":"a b","analyzer":"standard","disable_coord":true,"boost":2,
            "high_freq_operator":"AND","low_freq_operator":"and","cutoff_frequency":"0.5",
            "minimum_should_match":{"low_freq":"2","high_freq":"75%"},"_name":"n"}}"#,
    );
    assert_eq!(boost, 2.0);
    assert_eq!(q.text, "a b");
    assert_eq!(q.analyzer.as_deref(), Some("standard"));
    assert_eq!(q.low_freq_minimum_should_match.as_deref(), Some("2"));
    assert_eq!(q.high_freq_minimum_should_match.as_deref(), Some("75%"));
    assert_eq!(
        (q.high_freq_operator, q.low_freq_operator),
        (Operator::And, Operator::And)
    );
    assert_eq!(q.cutoff_frequency, 0.5);
    // A plain `minimum_should_match` is the rare terms'; a number's text
    // is the query's.
    let (q, _) = common(r#"{"body":{"query":7,"minimum_should_match":3}}"#);
    assert_eq!(q.text, "7");
    assert_eq!(q.low_freq_minimum_should_match.as_deref(), Some("3"));
    assert_eq!(q.high_freq_minimum_should_match, None);
    // Java's loop passes over a null parameter and an unknown one with a
    // null value.
    let (q, boost) = common(
        r#"{"body":{"query":"a","boost":null,"cutoff_frequency":null,"high_freq_operator":null,
            "low_freq_operator":null,"analyzer":null,"slop":null,"minimum_should_match":null}}"#,
    );
    assert_eq!(
        (q.text.as_str(), boost, q.cutoff_frequency),
        ("a", 1.0, 0.01)
    );
    assert_eq!((q.analyzer, q.low_freq_minimum_should_match), (None, None));
    // Java's loop passes over an array, reading each value in turn.
    let (q, _) = common(r#"{"body":{"query":["a","b c"]}}"#);
    assert_eq!(q.text, "b c");
}

#[test]
fn the_query_is_refused_with_the_builder_s_messages() {
    let cases = [
        (
            r#"{"a":"x","b":"y"}"#,
            "parsing_exception",
            "[common] query doesn't support multiple fields, found [a] and [b]",
        ),
        (
            r#"{"a":{"query":"x"},"b":{"query":"y"}}"#,
            "parsing_exception",
            "[common] query doesn't support multiple fields, found [a] and [b]",
        ),
        (
            r#"{"a":{"query":"x","slop":1}}"#,
            "parsing_exception",
            "[common] query does not support [slop]",
        ),
        (
            r#"{"a":{"query":"x","fuzziness":{}}}"#,
            "parsing_exception",
            "[common] query does not support [fuzziness]",
        ),
        (
            r#"{"a":{"query":"x","minimum_should_match":{"mid":"1"}}}"#,
            "parsing_exception",
            "[common] query does not support [mid] for [minimum_should_match]",
        ),
        (
            r#"{"a":{"query":"x","minimum_should_match":{"low_freq":[1]}}}"#,
            "parsing_exception",
            "[common] unexpected token type [START_ARRAY] after [low_freq]",
        ),
        (
            r#"{"a":{"query":"x","low_freq_operator":"xor"}}"#,
            "illegal_argument_exception",
            "No enum constant org.opensearch.index.query.Operator.XOR",
        ),
        (
            r#"{"a":{"query":"x","minimum_should_match":{"low_freq":null}}}"#,
            "parsing_exception",
            "[common] unexpected token type [VALUE_NULL] after [low_freq]",
        ),
        (
            r#"{"":"x"}"#,
            "illegal_argument_exception",
            "field name is null or empty",
        ),
        (
            r#"{"a":{}}"#,
            "illegal_argument_exception",
            "text cannot be null",
        ),
        (
            r#"{"a":null}"#,
            "illegal_argument_exception",
            "text cannot be null",
        ),
        (
            r#"{}"#,
            "illegal_argument_exception",
            "field name is null or empty",
        ),
        (
            r#"{"a":["x"]}"#,
            "parsing_exception",
            "Can't get text on a START_ARRAY",
        ),
    ];
    for (body, kind, reason) in cases {
        let f = refused(body);
        assert_eq!((f.kind, f.reason.as_str()), (kind, reason), "{body}");
    }
}

const MAPPING: &str = r#"{"properties":{"t":{"type":"text"},"tag":{"type":"keyword"},
    "norm":{"type":"keyword","normalizer":"lowercase"},
    "p":{"type":"text","analyzer":"ext_s"}}}"#;

/// Splits on spaces.
struct Spaces;

impl PinnedTokens for Spaces {
    fn tokens(&self, analyzer: &str, text: &str) -> Result<Vec<Token>, String> {
        assert_eq!(analyzer, "ext_s");
        Ok(text
            .split(' ')
            .filter(|w| !w.is_empty())
            .map(|w| Token {
                term: w.to_owned(),
                start: 0,
                end: 0,
                increment: 1,
            })
            .collect())
    }
}

fn built(body: &str) -> Result<Clause, Failure> {
    let pins = vec!["ext_s".to_owned()];
    let mapping = Mapping::from_json_pinned(MAPPING, &pins).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: Some(&Spaces),
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let (q, _) = common(body);
    build(&cx, &q)
}

fn built_query(body: &str) -> CommonTermsQuery {
    match built(body) {
        Ok(Clause::Extended(e)) => match *e {
            ExtendedQuery::CommonTerms(q) => q,
            other => panic!("{other:?}"),
        },
        other => panic!("{body}: {other:?}"),
    }
}

fn terms(q: &CommonTermsQuery) -> Vec<(&str, &str)> {
    q.terms
        .iter()
        .map(|(f, t)| (f.as_str(), std::str::from_utf8(t).expect("utf-8")))
        .collect()
}

#[test]
fn the_query_builds_the_engine_s_common_terms_query() {
    let q = built_query(r#"{"t":"The Quick the fox"}"#);
    assert_eq!(
        terms(&q),
        [("t", "the"), ("t", "quick"), ("t", "the"), ("t", "fox")]
    );
    assert_eq!(
        (q.high_freq_occur, q.low_freq_occur, q.max_term_frequency),
        (Occur::Should, Occur::Should, 0.01)
    );
    assert_eq!(q.low_freq_min_should_match_by_count, None);
    assert_eq!(q.high_freq_min_should_match_by_count, None);
    // Lucene's float minimums stay 0, as the subclass leaves them.
    assert_eq!(
        (
            q.low_freq_min_nr_should_match,
            q.high_freq_min_nr_should_match
        ),
        (0.0, 0.0)
    );
    let q = built_query(
        r#"{"t":{"query":"a b c d","high_freq_operator":"and","low_freq_operator":"or",
            "cutoff_frequency":3,"minimum_should_match":{"low_freq":"2<75%","high_freq":"-1"}}}"#,
    );
    assert_eq!(
        (q.high_freq_occur, q.low_freq_occur, q.max_term_frequency),
        (Occur::Must, Occur::Should, 3.0)
    );
    assert_eq!(
        q.low_freq_min_should_match_by_count,
        Some(vec![0, 1, 2, 2, 3])
    );
    // A required group reads no minimum.
    assert_eq!(q.high_freq_min_should_match_by_count, None);
    let q = built_query(r#"{"t":{"query":"a b c d","minimum_should_match":{"high_freq":"-1"}}}"#);
    assert_eq!(q.low_freq_min_should_match_by_count, None);
    assert_eq!(
        q.high_freq_min_should_match_by_count,
        Some(vec![0, 0, 1, 2, 3])
    );
    // Its terms' field is scored, so its norms are read.
    let mut whole = lucene_search::BooleanQuery::default();
    whole.must.push(q.into());
    assert_eq!(crate::search_query_fields::scored_fields(&whole), ["t"]);
    // A keyword field's whole text is one term; a pinned field's terms are
    // its analyzer's; an unmapped field is analysed as text.
    assert_eq!(terms(&built_query(r#"{"tag":"A b"}"#)), [("tag", "A b")]);
    assert_eq!(
        terms(&built_query(r#"{"p":"A b"}"#)),
        [("p", "A"), ("p", "b")]
    );
    assert_eq!(
        terms(&built_query(r#"{"nope":"A b"}"#)),
        [("nope", "a"), ("nope", "b")]
    );
}

#[test]
fn the_query_refuses_what_this_node_cannot_answer() {
    let f = built(r#"{"t":{"query":"a","analyzer":"whitespace"}}"#).expect_err("refused");
    assert_eq!(
        f.reason,
        "[common] an [analyzer] other than [standard] is not supported by this node yet"
    );
    let f = built(r#"{"norm":"A b"}"#).expect_err("refused");
    assert!(
        f.reason.starts_with("searching ")
            && f.reason
                .ends_with(" [norm] is not supported by this node yet"),
        "{}",
        f.reason
    );
    let f = built(r#"{"t":{"query":"a b","minimum_should_match":"x%"}}"#).expect_err("refused");
    assert_eq!(
        (f.kind, f.reason.as_str()),
        ("number_format_exception", "For input string: \"x\"")
    );
    // The searcher counts each distinct term as a leaf, and refuses one
    // past its limit and one more: 1,025 pass, 1,026 do not.
    let words = |n: usize| {
        (0..n)
            .map(|i| format!("w{i}"))
            .collect::<Vec<_>>()
            .join(" ")
    };
    let at = format!(r#"{{"t":"{}"}}"#, words(1025));
    assert_eq!(built_query(&at).terms.len(), 1025);
    let f = built(&format!(r#"{{"t":"{}"}}"#, words(1026))).expect_err("refused");
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "too_many_nested_clauses",
            "Query contains too many nested clauses; maxClauseCount is set to 1024"
        )
    );
    // A repeated term is one leaf, but a clause of its group each time: past
    // what two groups hold, a text is refused whatever its frequencies.
    let repeated = |n: usize| format!(r#"{{"t":"{}"}}"#, vec!["w0"; n].join(" "));
    assert_eq!(built_query(&repeated(2048)).terms.len(), 2048);
    let f = built(&repeated(2049)).expect_err("refused");
    assert_eq!(
        (f.kind, f.reason.as_str()),
        ("too_many_clauses", "maxClauseCount is set to 1024")
    );
    // A minimum is computed only where Java computes it: for an optional
    // group of two terms or more.
    for body in [
        r#"{"t":{"query":"a","minimum_should_match":"x%"}}"#,
        r#"{"t":{"query":"a b","low_freq_operator":"and","minimum_should_match":"x%"}}"#,
        r#"{"t":{"query":"a b","high_freq_operator":"and","minimum_should_match":{"high_freq":"x%"}}}"#,
    ] {
        let q = built_query(body);
        assert_eq!(q.low_freq_min_should_match_by_count, None, "{body}");
        assert_eq!(q.high_freq_min_should_match_by_count, None, "{body}");
    }
}

const DOCS: usize = 40;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("common", DOCS).segments_of(15).with_texts(1);
    let config = BudgetConfig::new(4 << 20)
        .with_pool(Pool::Transport, 4 << 20)
        .expect("fits");
    let budget = MemoryBudget::new(&config);
    let buffers = BufferPool::new(&budget, Pool::Transport, SMALL_BUFFER, 8).expect("fits");
    let store = PooledStore::new(Emulator::new(64 << 20, 1), buffers);
    for (key, bytes) in blobs("", &spec) {
        store.put(&key, &mut SliceSource::new(&bytes)).expect("put");
    }
    let cache = StdArc::new(PageCache::new(PageCacheConfig::default()).expect("page cache"));
    open_shard(StdArc::new(store), cache, "", &spec.name, 0).expect("opens")
}

fn hits(shard: &OpenShard<Emulator>, query: &str) -> Hits {
    let body = format!(r#"{{"size":100,"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
        .unwrap_or_else(|e| panic!("{query}: {e:?}"))
}

fn docs(h: &Hits) -> Vec<i32> {
    let mut out: Vec<i32> = h.hits.iter().map(|h| h.doc).collect();
    out.sort_unstable();
    out
}

/// The documents whose `x0` holds a word that `has` accepts.
fn holding(has: impl Fn(&[String]) -> bool) -> Vec<i32> {
    (0..DOCS)
        .filter(|i| has(&doc_words(*i, 0)))
        .map(|i| i32::try_from(i).expect("small"))
        .collect()
}

fn has(words: &[String], w: &str) -> bool {
    words.iter().any(|x| x == w)
}

#[test]
fn a_search_requires_the_rare_terms_and_scores_the_frequent_ones() {
    let shard = shard();
    // Of 40 documents, a `w` word is in one and a `u` word in about three:
    // past the default cutoff (1% of 40, rounded up to 1), `u3` is frequent.
    let rare = holding(|w| has(w, "w3"));
    let frequent = holding(|w| has(w, "u3"));
    assert_eq!(rare.len(), 1);
    assert!(frequent.len() > 1);
    let h = hits(&shard, r#"{"common":{"x0":"w3 u3"}}"#);
    assert_eq!(docs(&h), rare, "the rare term is required");
    let plain = hits(&shard, r#"{"match":{"x0":"w3"}}"#);
    assert_eq!(h.hits[0].score, plain.hits[0].score);
    assert!(h.hits[0].score.expect("scored") > 0.0);
    // Two rare terms: either, unless both are required, by the operator or
    // the minimum.
    let either = holding(|w| has(w, "w3") || has(w, "w4"));
    assert_eq!(either.len(), 2);
    assert_eq!(docs(&hits(&shard, r#"{"common":{"x0":"w3 w4"}}"#)), either);
    for q in [
        r#"{"common":{"x0":{"query":"w3 w4","low_freq_operator":"and"}}}"#,
        r#"{"common":{"x0":{"query":"w3 w4","minimum_should_match":"100%"}}}"#,
    ] {
        assert!(hits(&shard, q).hits.is_empty(), "{q}");
    }
    assert_eq!(
        docs(&hits(
            &shard,
            r#"{"common":{"x0":{"query":"w3 w4","minimum_should_match":"50%"}}}"#
        )),
        either
    );
    // Only frequent terms: all required, unless a minimum says otherwise.
    let u = holding(|w| has(w, "u3") || has(w, "u5"));
    assert!(hits(&shard, r#"{"common":{"x0":"u3 u5"}}"#).hits.is_empty());
    assert_eq!(
        docs(&hits(
            &shard,
            r#"{"common":{"x0":{"query":"u3 u5","minimum_should_match":{"high_freq":1}}}}"#
        )),
        u
    );
    // A count cutoff above every frequency makes every term rare.
    let any = holding(|w| has(w, "w3") || has(w, "u3"));
    assert_eq!(
        docs(&hits(
            &shard,
            r#"{"common":{"x0":{"query":"w3 u3","cutoff_frequency":10}}}"#
        )),
        any
    );
}

#[test]
fn a_sorted_min_score_or_terminated_search_rewrites_the_query_too() {
    let shard = shard();
    let rare = holding(|w| has(w, "w3"));
    for body in [
        r#"{"size":100,"sort":[{"_doc":"asc"}],"query":{"common":{"x0":"w3 u3"}}}"#,
        r#"{"size":100,"min_score":0.01,"query":{"common":{"x0":"w3 u3"}}}"#,
        r#"{"size":100,"terminate_after":100,"query":{"common":{"x0":"w3 u3"}}}"#,
    ] {
        let source = parse_chunks([body.as_bytes()]).expect("parses");
        let h = search(&shard, "idx", &source, &Analyzer::standard(None))
            .unwrap_or_else(|e| panic!("{body}: {e:?}"));
        assert_eq!(docs(&h), rare, "{body}");
    }
}
