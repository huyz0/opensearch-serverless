//! Tests of the `more_like_this` query; compiled only under `#[cfg(test)]`.

// ARITH: test arithmetic on small counts; an overflow panics in the test.
#![allow(clippy::arithmetic_side_effects)]

use std::sync::Arc as StdArc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, doc_words};

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;
use crate::mapping::Mapping;
use crate::search::{Hits, search};
use crate::{OpenShard, open_shard};

fn parsed(body: &str) -> Result<More, Failure> {
    match parse_chunks([format!(r#"{{"query":{{"more_like_this":{body}}}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => Ok(*m),
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn mlt(body: &str) -> (MoreLikeThis, f32) {
    match parsed(body) {
        Ok(More::MoreLikeThis(q, boost)) => (*q, boost),
        other => panic!("{other:?}"),
    }
}

fn refused(body: &str) -> Failure {
    match parsed(body) {
        Err(f) => f,
        Ok(m) => panic!("parsed {m:?}"),
    }
}

#[test]
fn every_parameter_is_read_and_the_defaults_are_opensearch_s() {
    let (q, boost) = mlt(r#"{"like":"a b"}"#);
    assert_eq!(boost, 1.0);
    assert_eq!(
        q,
        MoreLikeThis {
            fields: None,
            like: vec!["a b".into()],
            unlike: Vec::new(),
            max_query_terms: 25,
            min_term_freq: 2,
            min_doc_freq: 5,
            max_doc_freq: i32::MAX,
            min_word_length: 0,
            max_word_length: 0,
            stop_words: None,
            analyzer: None,
            minimum_should_match: "30%".into(),
            boost_terms: 0.0,
            fail_on_unsupported_field: true,
        }
    );
    let (q, boost) = mlt(
        r#"{"fields":["t","k"],"like":["a",3,true],"unlike":"x","max_query_terms":"7",
        "min_term_freq":1,"min_doc_freq":0,"max_doc_freq":9,"min_word_length":2,
        "max_word_length":5,"stop_words":["the"],"analyzer":"standard",
        "minimum_should_match":"2","boost_terms":1.5,"include":true,
        "fail_on_unsupported_field":false,"boost":2,"analyzer":null}"#,
    );
    assert_eq!(boost, 2.0);
    assert_eq!(q.fields, Some(vec!["t".to_owned(), "k".to_owned()]));
    assert_eq!(q.like, ["a", "3", "true"]);
    assert_eq!(q.unlike, ["x"]);
    assert_eq!(
        (
            q.max_query_terms,
            q.min_term_freq,
            q.min_doc_freq,
            q.max_doc_freq
        ),
        (7, 1, 0, 9)
    );
    assert_eq!((q.min_word_length, q.max_word_length), (2, 5));
    assert_eq!(q.stop_words, Some(vec!["the".to_owned()]));
    // A null is skipped, so the earlier `analyzer` stands.
    assert_eq!(q.analyzer.as_deref(), Some("standard"));
    assert_eq!(q.minimum_should_match, "2");
    assert_eq!(q.boost_terms, 1.5);
    assert!(!q.fail_on_unsupported_field);
    let (q, _) = mlt(r#"{"unlike":["u","v"],"like":"a"}"#);
    assert_eq!(q.unlike, ["u", "v"]);
}

#[test]
fn what_opensearch_refuses_is_refused_with_its_message() {
    let f = refused(r#"{"fields":["t"]}"#);
    assert!(
        f.reason
            .contains("more_like_this requires 'like' to be specified"),
        "{f:?}"
    );
    let f = refused(r#"{"like":"a","fields":[]}"#);
    assert!(
        f.reason
            .contains("more_like_this requires 'fields' to be non-empty"),
        "{f:?}"
    );
    for (body, param) in [
        (r#"{"like":"a","nope":1}"#, "nope"),
        (r#"{"like":"a","fields":"t"}"#, "fields"),
        (r#"{"like":"a","nope":[]}"#, "nope"),
        (r#"{"like":"a","fields":{}}"#, "fields"),
    ] {
        let f = refused(body);
        assert!(
            f.reason
                .contains(&format!("[mlt] query does not support [{param}]")),
            "{body}: {f:?}"
        );
    }
    for body in [r#"{"like":[null]}"#, r#"{"like":[["a"]]}"#] {
        let f = refused(body);
        assert!(
            f.reason
                .contains("Content of 'like' parameter should either be a string or an object"),
            "{body}: {f:?}"
        );
    }
    for body in [
        r#"{"like":{"_id":"1"}}"#,
        r#"{"like":[{"_id":"1"}]}"#,
        r#"{"like":"a","unlike":{"_id":"1"}}"#,
    ] {
        let f = refused(body);
        assert!(
            f.reason.contains("a liked or unliked document"),
            "{body}: {f:?}"
        );
    }
    for n in ["0", "-1"] {
        let f = refused(&format!(r#"{{"like":"a","max_query_terms":{n}}}"#));
        assert!(
            f.reason
                .contains("requires 'maxQueryTerms' to be greater than 0"),
            "{n}: {f:?}"
        );
    }
    let f = refused(r#"{"like":"a","stop_words":[{}]}"#);
    assert!(
        f.reason.contains("Can't get text on a START_OBJECT"),
        "{f:?}"
    );
}

const MAPPING: &str = r#"{"properties":{"title":{"type":"text"},"body":{"type":"text"},
    "tag":{"type":"keyword"},"year":{"type":"integer"},"at":{"type":"geo_point"},
    "hidden":{"type":"text","index":false}}}"#;

fn built(body: &str) -> Result<Clause, Failure> {
    let mapping = Mapping::from_json(MAPPING).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let (q, _) = mlt(body);
    build(&cx, &q)
}

fn search_of(body: &str) -> MoreLikeThisSearch {
    match built(body) {
        Ok(Clause::Extended(e)) => match *e {
            ExtendedQuery::MoreLikeThisSearch(s) => s,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn build_failure(body: &str) -> Failure {
    match built(body) {
        Err(f) => f,
        Ok(q) => panic!("built {q:?}"),
    }
}

/// The words of the one group, as `word:count`.
fn words_of(s: &MoreLikeThisSearch) -> Vec<String> {
    s.parts[0].groups[0]
        .words
        .iter()
        .map(|(w, n)| format!("{w}:{n}"))
        .collect()
}

#[test]
fn the_fields_must_be_text_or_keyword_and_be_named() {
    let f = build_failure(r#"{"like":"a"}"#);
    assert_eq!(f.kind, "illegal_argument_exception");
    assert!(
        f.reason
            .contains("cannot infer the field to analyze the free text"),
        "{f:?}"
    );
    let f = build_failure(r#"{"like":"a","fields":["title","year"]}"#);
    assert!(
        f.reason
            .contains("more_like_this only supports text/keyword fields: [year]"),
        "{f:?}"
    );
    let s = search_of(
        r#"{"like":"a","fields":["year","nope","tag"],"fail_on_unsupported_field":false}"#,
    );
    assert_eq!(s.parts[0].groups[0].fields, ["nope", "tag"]);
    // Only the type counts: a geo_point is unsupported like any other type,
    // and a text field that is not indexed is kept.
    let f = build_failure(r#"{"like":"a","fields":["at"]}"#);
    assert!(
        f.reason
            .contains("more_like_this only supports text/keyword fields: [at]"),
        "{f:?}"
    );
    let s = search_of(r#"{"like":"a","fields":["at","hidden"],"fail_on_unsupported_field":false}"#);
    assert_eq!(s.parts[0].groups[0].fields, ["hidden"]);
    let none = built(r#"{"like":"a","fields":["year"],"fail_on_unsupported_field":false}"#);
    assert!(matches!(none, Ok(Clause::MatchNoDocs(_))), "{none:?}");
    let f = build_failure(r#"{"like":"a","fields":["title"],"analyzer":"whitespace"}"#);
    assert!(
        f.reason.contains("[analyzer] other than [standard]"),
        "{f:?}"
    );
}

#[test]
fn the_like_texts_are_counted_in_java_hash_order_less_noise_and_unliked_words() {
    let s = search_of(
        r#"{"like":["The quick fox","the fox jumps over"],"fields":["title","body"],
        "max_query_terms":3,"min_term_freq":1,"min_doc_freq":0,"max_doc_freq":8,
        "boost_terms":2}"#,
    );
    // Lowercased by the standard analyzer, counted across texts, in the
    // order Java's 16-bucket `HashMap` iterates these keys (worked out from
    // `String.hashCode`: buckets 4, 9, 10, 11, 13).
    assert_eq!(
        words_of(&s),
        ["the:2", "over:1", "quick:1", "jumps:1", "fox:2"]
    );
    assert_eq!(s.parts[0].groups[0].fields, ["title", "body"]);
    assert_eq!(
        (
            s.min_term_freq,
            s.min_doc_freq,
            s.max_doc_freq,
            s.max_query_terms
        ),
        (1, 0, 8, 3)
    );
    assert!(s.boost);
    assert_eq!(s.boost_factor, 2.0);
    // "30%" of 0..=3 clauses.
    assert_eq!(s.parts[0].minimum_should_match, [0, 0, 0, 0]);

    let s = search_of(
        r#"{"like":"the quick brown fox jumped","unlike":"Brown dog","fields":["title"],
        "stop_words":["the"],"min_word_length":4,"max_word_length":5,
        "minimum_should_match":"-1"}"#,
    );
    // "the" a stop word, "fox" too short, "jumped" too long, "brown" unliked.
    assert_eq!(words_of(&s), ["quick:1"]);
    assert_eq!(s.parts[0].minimum_should_match, [0, 0]);
    assert!(!s.boost);
}

#[test]
fn a_like_text_counts_its_first_five_thousand_tokens() {
    let mut text = "w ".repeat(MAX_TOKENS_PARSED - 1);
    text.push_str("last after");
    let body = format!(r#"{{"like":["{text}","again"],"fields":["title"]}}"#);
    let s = search_of(&body);
    let mut got = words_of(&s);
    got.sort();
    assert_eq!(
        got,
        ["again:1", "last:1", &format!("w:{}", MAX_TOKENS_PARSED - 1)]
    );
}

#[test]
fn a_keyword_field_s_text_is_one_word_and_minimums_cover_every_count() {
    let s = search_of(
        r#"{"like":["New York","New York","x"],"fields":["tag","title"],
        "minimum_should_match":"2","max_query_terms":5}"#,
    );
    let mut got = words_of(&s);
    got.sort();
    assert_eq!(got, ["New York:2", "x:1"]);
    // Two distinct words keep at most two clauses; "2" of fewer than two
    // clauses still asks for two, as `calculateMinShouldMatch` does.
    assert_eq!(s.parts[0].minimum_should_match, [2, 2, 2]);
}

const DOCS: usize = 40;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("mlt", DOCS).segments_of(15).with_texts(1);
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

fn docs(h: &Hits) -> Vec<(i64, u32)> {
    h.hits
        .iter()
        .map(|d| (i64::from(d.doc), d.score.map_or(0, f32::to_bits)))
        .collect()
}

#[test]
fn a_search_matches_and_scores_as_the_disjunction_of_the_interesting_words() {
    let shard = shard();
    // Document 1's words: one in a single document, one in three or four.
    let words = doc_words(1, 0);
    let like = words.join(" ");
    let mlt = format!(
        r#"{{"more_like_this":{{"fields":["x0"],"like":"{like} nosuch","min_term_freq":1,"min_doc_freq":1}}}}"#
    );
    let direct = format!(
        r#"{{"bool":{{"should":[{{"term":{{"x0":"{}"}}}},{{"term":{{"x0":"{}"}}}}]}}}}"#,
        words[0], words[1]
    );
    let got = hits(&shard, &format!(r#"{{"bool":{{"should":[{mlt}]}}}}"#));
    let want = hits(&shard, &format!(r#"{{"bool":{{"should":[{direct}]}}}}"#));
    assert!(got.total > 1, "{got:?}");
    assert_eq!(got.total, want.total);
    assert_eq!(docs(&got), docs(&want));
    // One term kept: the rarer word, whose documents are a subset.
    let one = format!(
        r#"{{"more_like_this":{{"fields":["x0"],"like":"{like}","min_term_freq":1,"min_doc_freq":1,"max_query_terms":1}}}}"#
    );
    let rare = hits(&shard, &format!(r#"{{"term":{{"x0":"{}"}}}}"#, words[0]));
    let got = hits(&shard, &one);
    assert_eq!(
        got.hits.iter().map(|d| d.doc).collect::<Vec<_>>(),
        rare.hits.iter().map(|d| d.doc).collect::<Vec<_>>()
    );
    // The defaults ask for each word twice in the text: none is.
    let defaults = format!(r#"{{"more_like_this":{{"fields":["x0"],"like":"{like}"}}}}"#);
    assert_eq!(hits(&shard, &defaults).total, 0);
}

fn texts(n: usize, words_each: usize, from: usize) -> Vec<String> {
    (0..n)
        .map(|t| {
            (0..words_each)
                .map(|w| format!("w{}", from + t * words_each + w))
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect()
}

#[test]
fn texts_and_distinct_words_past_their_limits_are_refused() {
    let at = |like: &[String], unlike: &[String]| {
        format!(r#"{{"like":{like:?},"unlike":{unlike:?},"fields":["title"],"min_term_freq":1}}"#)
    };
    let one = vec!["a".to_owned()];
    let many: Vec<String> = (0..MAX_TEXTS).map(|i| format!("t{i}")).collect();
    assert_eq!(words_of(&search_of(&at(&many, &[]))).len(), MAX_TEXTS);
    let f = build_failure(&at(&many, &one));
    assert_eq!(f.kind, "illegal_argument_exception");
    assert!(
        f.reason
            .contains("holds more than [1024] like and unlike texts"),
        "{f:?}"
    );

    // Three texts of 5,000 words and one of the rest reach the limit.
    let mut like = texts(3, MAX_TOKENS_PARSED, 0);
    like.extend(texts(
        1,
        MAX_WORDS - 3 * MAX_TOKENS_PARSED,
        3 * MAX_TOKENS_PARSED,
    ));
    assert_eq!(words_of(&search_of(&at(&like, &[]))).len(), MAX_WORDS);
    like.push("one more".to_owned());
    let f = build_failure(&at(&like, &[]));
    assert!(
        f.reason.contains("more than [16384] distinct like words"),
        "{f:?}"
    );
    // A word seen before is not a new one.
    like.pop();
    like.push("w0 w1".to_owned());
    assert_eq!(words_of(&search_of(&at(&like, &[]))).len(), MAX_WORDS);

    let unlike = texts(1, MAX_WORDS, 0);
    assert!(built(&at(&one, &unlike)).is_ok());
    let unlike = texts(1, MAX_WORDS + 1, 0);
    let f = build_failure(&at(&one, &unlike));
    assert!(
        f.reason.contains("more than [16384] distinct unlike words"),
        "{f:?}"
    );
}
