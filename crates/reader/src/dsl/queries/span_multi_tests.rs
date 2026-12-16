//! Tests of `span_multi`: its parser, its builder, and searches on a shard;
//! compiled only under `#[cfg(test)]`.

use std::sync::Arc as StdArc;

use lucene_analysis::Analyzer;
use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, doc_words};

use super::super::spans_build::build as build_span;
use super::*;
use crate::dsl::parse_chunks;
use crate::mapping::Mapping;
use crate::search::{Hits, search};
use crate::{OpenShard, open_shard};

const MAPPING: &str = r#"{"properties":{"t":{"type":"text"},"tag":{"type":"keyword"},
    "n":{"type":"long"}}}"#;

fn parsed(query: &str) -> Result<More, Failure> {
    match parse_chunks([format!(r#"{{"query":{query}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => Ok(*m),
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn refused(query: &str, kind: &str, reason: &str) {
    match parsed(query) {
        Err(f) => {
            assert_eq!(f.kind, kind, "{query}: {f:?}");
            assert_eq!(f.reason, reason, "{query}: {f:?}");
        }
        Ok(m) => panic!("{query}: parsed {m:?}"),
    }
}

fn multi(inner: &str) -> String {
    format!(r#"{{"span_multi":{{"match":{inner}}}}}"#)
}

fn built(query: &str) -> Result<Clause, Failure> {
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
    match parsed(query).expect("parses") {
        More::Span(s, _) => build_span(&cx, &s),
        other => panic!("{other:?}"),
    }
}

/// The built query as Lucene prints it.
fn tree(query: &str) -> String {
    match built(query) {
        Ok(Clause::Extended(e)) => match *e {
            ExtendedQuery::Span(n) => n.to_string(),
            other => panic!("{other:?}"),
        },
        other => panic!("{query}: {other:?}"),
    }
}

fn failure(query: &str, kind: &str, reason: &str) {
    match built(query) {
        Err(f) => {
            assert_eq!(f.kind, kind, "{query}: {f:?}");
            assert_eq!(f.reason, reason, "{query}: {f:?}");
        }
        Ok(q) => panic!("{query}: built {q:?}"),
    }
}

#[test]
fn span_multi_reads_its_match_query_boost_and_name() {
    let inner = r#"{"prefix":{"t":"ap"}}"#;
    match parsed(&format!(
        r#"{{"span_multi":{{"match":{inner},"boost":2}}}}"#
    )) {
        Ok(More::Span(s, boost)) => {
            assert_eq!(boost, 2.0);
            assert!(matches!(*s, Span::Multi(_)), "{s:?}");
        }
        other => panic!("{other:?}"),
    }
    let named = format!(r#"{{"query":{{"span_multi":{{"match":{inner},"_name":"n"}}}}}}"#);
    match parse_chunks([named.as_bytes()]).expect("parses").query {
        Some(Query::Named(n)) => assert_eq!(n.name, "n"),
        other => panic!("{other:?}"),
    }
    // Every multi-term query is accepted.
    for inner in [
        r#"{"wildcard":{"t":"a*"}}"#,
        r#"{"regexp":{"t":"a.*"}}"#,
        r#"{"fuzzy":{"t":"ab"}}"#,
        r#"{"range":{"n":{"gte":1}}}"#,
        r#"{"prefix":{"t":{"value":"A","case_insensitive":true}}}"#,
    ] {
        assert!(
            matches!(parsed(&multi(inner)), Ok(More::Span(..))),
            "{inner}"
        );
    }
}

#[test]
fn span_multi_refuses_what_opensearch_refuses() {
    const NOT_MULTI: &str = "[span_multi] [match] must be of type multi term query";
    refused(
        &multi(r#"{"term":{"t":"a"}}"#),
        "parsing_exception",
        NOT_MULTI,
    );
    refused(
        &multi(r#"{"term":{"t":{"value":"a","case_insensitive":true}}}"#),
        "parsing_exception",
        NOT_MULTI,
    );
    refused(
        &multi(r#"{"match_all":{}}"#),
        "parsing_exception",
        NOT_MULTI,
    );
    refused(
        r#"{"span_multi":{"boost":2}}"#,
        "parsing_exception",
        "[span_multi] must have [match] multi term query clause",
    );
    refused(
        r#"{"span_multi":{"match":{"prefix":{"t":"a"}},"other":1}}"#,
        "parsing_exception",
        "[span_multi] query does not support [other]",
    );
    refused(
        r#"{"span_multi":{"query":{"prefix":{"t":"a"}}}}"#,
        "parsing_exception",
        "[span_multi] query does not support [query]",
    );
    refused(
        &multi(r#"{"prefix":{"t":{"value":"a","_name":"x"}}}"#),
        "illegal_argument_exception",
        "a [_name] on the [match] clause of [span_multi] is not supported by this node yet",
    );
}

#[test]
fn span_multi_builds_lucene_s_wrapper() {
    assert_eq!(
        tree(&multi(r#"{"prefix":{"t":"ap"}}"#)),
        "SpanMultiTermQueryWrapper(t:ap*)"
    );
    // `spanPrefixQuery` reads neither the inner boost nor `case_insensitive`.
    assert_eq!(
        tree(&multi(
            r#"{"prefix":{"t":{"value":"Ap","case_insensitive":true,"boost":3}}}"#
        )),
        "SpanMultiTermQueryWrapper(t:Ap*)"
    );
    assert_eq!(
        tree(&multi(r#"{"wildcard":{"tag":{"value":"a?c*","boost":3}}}"#)),
        "SpanMultiTermQueryWrapper(tag:a?c*)"
    );
    assert_eq!(
        tree(&multi(r#"{"regexp":{"t":"a.c"}}"#)),
        "SpanMultiTermQueryWrapper(t:/a.c/)"
    );
    // `case_insensitive` wildcard and regexp wrap their automaton query.
    for inner in [
        r#"{"wildcard":{"t":{"value":"A*","case_insensitive":true}}}"#,
        r#"{"regexp":{"t":{"value":"A.*","case_insensitive":true}}}"#,
    ] {
        assert!(
            tree(&multi(inner)).starts_with("SpanMultiTermQueryWrapper("),
            "{inner}"
        );
    }
    // An unmapped field matches nothing, reporting the inner query's field.
    for inner in [
        r#"{"prefix":{"absent":"a"}}"#,
        r#"{"wildcard":{"absent":"a*"}}"#,
        r#"{"regexp":{"absent":"a.*"}}"#,
        r#"{"wildcard":{"absent":{"value":"A*","case_insensitive":true}}}"#,
        r#"{"fuzzy":{"absent":"ab"}}"#,
        r#"{"range":{"absent":{"gte":1}}}"#,
    ] {
        assert_eq!(
            tree(&multi(inner)),
            "SpanMatchNoDocsQuery(absent)",
            "{inner}"
        );
    }
    // A range on a text field wraps its term range; the inner boost is
    // taken off, as Java takes off a `BoostQuery`.
    assert_eq!(
        tree(&multi(r#"{"range":{"t":{"gte":"a","lt":"c","boost":3}}}"#)),
        "SpanMultiTermQueryWrapper(t:[a TO c})"
    );
    // The outer boost boosts the span query.
    let boosted_body = r#"{"query":{"span_multi":{"match":{"prefix":{"t":"a"}},"boost":2}}}"#;
    let boosted = parse_chunks([boosted_body.as_bytes()]).expect("parses");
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
    match build(boosted.query.as_ref().expect("a query"), &cx) {
        Ok(Clause::Boost(b)) => assert_eq!(b.boost, 2.0),
        other => panic!("{other:?}"),
    }
    // Inside other span queries, with the same field rules.
    let near = format!(
        r#"{{"span_near":{{"clauses":[{},{{"span_term":{{"t":"b"}}}}],"slop":1}}}}"#,
        multi(r#"{"prefix":{"t":"a"}}"#)
    );
    assert_eq!(
        tree(&near),
        "spanNear([SpanMultiTermQueryWrapper(t:a*), t:b], 1, true)"
    );
}

#[test]
fn span_multi_refuses_what_this_node_cannot_build() {
    failure(
        &multi(r#"{"prefix":{"tag":"a"}}"#),
        "illegal_argument_exception",
        "Can only use span prefix queries on text fields - not on [tag] which is of type [keyword]",
    );
    failure(
        &multi(r#"{"prefix":{"n":"1"}}"#),
        "illegal_argument_exception",
        "Can only use span prefix queries on text fields - not on [n] which is of type [long]",
    );
    failure(
        &multi(r#"{"fuzzy":{"t":"ab"}}"#),
        "illegal_argument_exception",
        "a [fuzzy] query inside [span_multi] is not supported by this node yet",
    );
    // A keyword range is Java's `IndexOrDocValuesQuery`, which is no
    // multi-term query.
    failure(
        &multi(r#"{"range":{"tag":{"gte":"a"}}}"#),
        "illegal_argument_exception",
        "a [range] query inside [span_multi] is not supported by this node yet",
    );
    failure(
        &multi(r#"{"range":{"n":{"gte":1}}}"#),
        "illegal_argument_exception",
        "a [range] query inside [span_multi] is not supported by this node yet",
    );
    // The inner query's own refusal stands.
    failure(
        &multi(r#"{"wildcard":{"n":"1*"}}"#),
        "query_shard_exception",
        "Can only use wildcard queries on keyword and text fields - not on [n] which is of type [long]",
    );
}

const DOCS: usize = 40;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("span_multi", DOCS).segments_of(15).with_texts(2);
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

/// The matching documents, each scored above zero, in doc order.
fn docs(h: &Hits) -> Vec<usize> {
    let mut out: Vec<usize> = h
        .hits
        .iter()
        .map(|h| {
            assert!(h.score.expect("scored") > 0.0);
            usize::try_from(h.doc).expect("doc")
        })
        .collect();
    out.sort_unstable();
    out
}

fn want(keep: impl Fn(&str, &str) -> bool) -> Vec<usize> {
    (0..DOCS)
        .filter(|&i| {
            let [a, b] = doc_words(i, 0);
            keep(&a, &b)
        })
        .collect()
}

#[test]
fn span_multi_finds_the_documents_its_terms_match_in_place() {
    let shard = shard();
    let q = |body: &str| docs(&hits(&shard, body));
    let w1 = multi(r#"{"prefix":{"x0":"w1"}}"#);
    let w1_docs = want(|a, _| a.starts_with("w1"));
    assert!(w1_docs.len() > 1, "{w1_docs:?}");
    assert_eq!(q(&w1), w1_docs);
    // A wildcard and a regexp over the second word.
    let u = |b: &str| b.len() == 2 && b.starts_with('u');
    assert_eq!(q(&multi(r#"{"wildcard":{"x0":"u?"}}"#)), want(|_, b| u(b)));
    assert_eq!(
        q(&multi(r#"{"regexp":{"x0":"u[0-9]"}}"#)),
        want(|_, b| u(b))
    );
    // In order, the prefix's word then a one-digit `u` word.
    let ordered = format!(
        r#"{{"span_near":{{"clauses":[{w1},{}],"slop":0,"in_order":true}}}}"#,
        multi(r#"{"wildcard":{"x0":"u?"}}"#)
    );
    assert_eq!(q(&ordered), want(|a, b| a.starts_with("w1") && u(b)));
    // The reverse order finds none: the wrapper keeps each term's position.
    let reversed = format!(
        r#"{{"span_near":{{"clauses":[{},{w1}],"slop":0,"in_order":true}}}}"#,
        multi(r#"{"wildcard":{"x0":"u?"}}"#)
    );
    assert!(q(&reversed).is_empty());
    // Under `function_score` and `bool`, the same documents.
    let scored = format!(r#"{{"function_score":{{"query":{w1},"boost_mode":"replace"}}}}"#);
    assert_eq!(q(&scored), w1_docs);
    assert_eq!(q(&format!(r#"{{"bool":{{"must":[{w1}]}}}}"#)), w1_docs);
    // A range of the second word's terms, in place after the prefix's.
    let ranged = multi(r#"{"range":{"x0":{"gte":"u0","lt":"u5"}}}"#);
    let low = |b: &str| ("u0".."u5").contains(&b);
    let ranged_docs = want(|a, b| low(a) || low(b));
    assert!(
        ranged_docs.len() > 1 && ranged_docs.len() < DOCS,
        "{ranged_docs:?}"
    );
    assert_eq!(q(&ranged), ranged_docs);
    let after =
        format!(r#"{{"span_near":{{"clauses":[{w1},{ranged}],"slop":0,"in_order":true}}}}"#);
    let after_docs = want(|a, b| a.starts_with("w1") && low(b));
    assert!(!after_docs.is_empty());
    assert_eq!(q(&after), after_docs);
    // Nothing matches on an unmapped field.
    assert!(q(&multi(r#"{"prefix":{"absent":"w"}}"#)).is_empty());
}

/// A field that pins an analyzer refuses `prefix`, `wildcard` and `regexp`
/// inside `span_multi` as it refuses them alone.
#[test]
fn span_multi_is_refused_on_a_field_that_pins_an_analyzer() {
    let mapping = Mapping::from_json_pinned(
        r#"{"properties":{"t":{"type":"text","analyzer":"ext_a"},"title":{"type":"text"}}}"#,
        &["ext_a".to_owned()],
    )
    .expect("mapping");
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
    let on = |inner: &str| match parsed(&multi(inner)).expect("parses") {
        More::Span(s, _) => build_span(&cx, &s),
        other => panic!("{other:?}"),
    };
    for (kind, inner) in [
        ("prefix", r#"{"prefix":{"t":"zz"}}"#),
        ("wildcard", r#"{"wildcard":{"t":"zz*"}}"#),
        ("regexp", r#"{"regexp":{"t":"zz.*"}}"#),
    ] {
        let Err(f) = on(inner) else {
            panic!("{kind} built")
        };
        assert_eq!(
            f.reason,
            format!(
                "a [{kind}] query on field [t], which pins the analyzer [ext_a] is not supported \
                 by this node yet"
            )
        );
    }
    assert!(on(r#"{"prefix":{"title":"zz"}}"#).is_ok());
}
