//! Tests of the `terms_set` query; compiled only under `#[cfg(test)]`.

use std::sync::Arc as StdArc;

use lucene_analysis::Analyzer;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, TAGS, blobs, doc_tag, doc_words};

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;
use crate::lucene_query::to_lucene;
use crate::mapping::Mapping;
use crate::search::{Hits, ShardError, search};
use crate::{OpenShard, open_shard};

fn parsed(body: &str) -> Result<More, Failure> {
    match parse_chunks([format!(r#"{{"query":{body}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => Ok(*m),
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn refused(body: &str) -> Failure {
    match parsed(body) {
        Err(f) => f,
        Ok(m) => panic!("parsed {m:?}"),
    }
}

fn s(text: &str) -> Value {
    Value::Str(text.into())
}

#[test]
fn terms_set_reads_terms_a_minimum_and_a_boost() {
    let m = parsed(
        r#"{"terms_set":{"tag":{"terms":["a",2],"minimum_should_match_field":"n","boost":2}}}"#,
    )
    .unwrap_or_else(|f| panic!("{f:?}"));
    assert_eq!(
        m,
        More::TermsSet(
            Box::new(TermsSet {
                field: "tag".into(),
                values: vec![s("a"), Value::Number("2".into())],
                minimum: Minimum::Field("n".into()),
            }),
            2.0
        )
    );
    crate::painless_switch::set_for_this_thread(true);
    let m = parsed(
        r#"{"terms_set":{"tag":{"terms":[],"terms":["b"],"minimum_should_match_script":{"source":"params.num_terms"}}}}"#,
    )
    .unwrap_or_else(|f| panic!("{f:?}"));
    let More::TermsSet(q, boost) = m else {
        panic!("{m:?}")
    };
    assert_eq!(boost, 1.0);
    assert_eq!(q.values, vec![s("b")]);
    assert!(matches!(&q.minimum, Minimum::Script(sc) if sc.source == "params.num_terms"));
    let named = parse_chunks([
        br#"{"query":{"terms_set":{"tag":{"terms":["b"],"_name":"x"}}}}"#.as_slice(),
    ])
    .map(|s| s.query);
    assert!(
        matches!(&named, Ok(Some(Query::Named(n))) if n.name == "x"),
        "{named:?}"
    );
}

#[test]
fn terms_set_refuses_what_opensearch_refuses() {
    let f = refused(r#"{"terms_set":{}}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "parsing_exception",
            "[terms_set] unknown token [END_OBJECT]"
        )
    );
    let f = refused(r#"{"terms_set":{"tag":["a"]}}"#);
    assert_eq!(f.reason, "[terms_set] unknown token [START_ARRAY]");
    let f = refused(r#"{"terms_set":{"tag":{"terms":["a"]},"other":{}}}"#);
    assert_eq!(f.reason, "[terms_set] unknown token [FIELD_NAME]");
    let f = refused(r#"{"terms_set":{"tag":{"values":["a"]}}}"#);
    assert_eq!(f.reason, "[terms_set] query does not support [values]");
    let f = refused(r#"{"terms_set":{"tag":{"minimum_should_match_script":"x"}}}"#);
    assert_eq!(
        f.reason,
        "[terms_set] query does not support [minimum_should_match_script]"
    );
    let f = refused(r#"{"terms_set":{"tag":{"other":{}}}}"#);
    assert_eq!(f.reason, "[terms_set] query does not support [other]");
    let f = refused(r#"{"terms_set":{"tag":{"terms":["a"],"minimum_should_match_field":null}}}"#);
    assert_eq!(
        f.reason,
        "[terms_set] unknown token [VALUE_NULL] after [minimum_should_match_field]"
    );
    let f = refused(r#"{"terms_set":{"tag":{"terms":[null]}}}"#);
    assert_eq!(f.reason, "No value specified for terms query");
    crate::painless_switch::set_for_this_thread(true);
    let f = refused(
        r#"{"terms_set":{"tag":{"terms":["a"],"minimum_should_match_script":{"source":"1"},"minimum_should_match_field":"n"}}}"#,
    );
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "illegal_argument_exception",
            "A field has already been specified. Cannot specify both a field and script"
        )
    );
}

const MAPPING: &str = r#"{"properties":{"title":{"type":"text"},"tag":{"type":"keyword"},
    "year":{"type":"integer"},"n":{"type":"long"},"published":{"type":"date"},
    "price":{"type":"double"},"plain":{"type":"long","doc_values":false}}}"#;

fn built(body: &str) -> Result<lucene_search::BooleanQuery, Failure> {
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
    let source = parse_chunks([format!(r#"{{"query":{body}}}"#).as_bytes()]).expect("parses");
    to_lucene(source.query.as_ref().expect("a query"), &cx)
}

fn build_failure(body: &str) -> Failure {
    match built(body) {
        Err(f) => f,
        Ok(q) => panic!("built {q:?}"),
    }
}

fn ts(field: &str, terms: &str, minimum: &str) -> String {
    format!(r#"{{"terms_set":{{"{field}":{{"terms":{terms},{minimum}}}}}}}"#)
}

#[test]
fn terms_set_builds_a_covering_query_of_the_field_term_queries() {
    let q = built(&ts(
        "tag",
        r#"["a","b"]"#,
        r#""minimum_should_match_field":"n""#,
    ))
    .expect("builds");
    let Some(Clause::Extended(e)) = q.must.first() else {
        panic!("{q:?}")
    };
    let ExtendedQuery::Covering(c) = e.as_ref() else {
        panic!("{e:?}")
    };
    assert_eq!(c.queries.len(), 2);
    assert_eq!(c.minimum_number_match.describe(), "long(n)");
    // No terms match nothing, whatever the minimum.
    let none = built(&ts(
        "tag",
        "[]",
        r#""minimum_should_match_field":"missing""#,
    ))
    .expect("builds");
    assert!(
        matches!(none.must.first(), Some(Clause::MatchNoDocs(_))),
        "{none:?}"
    );
    // A date and an integer minimum are read as longs too.
    for field in ["published", "year"] {
        let minimum = format!(r#""minimum_should_match_field":"{field}""#);
        assert!(built(&ts("tag", r#"["a"]"#, &minimum)).is_ok(), "{field}");
    }
}

#[test]
fn terms_set_refuses_a_minimum_it_cannot_read() {
    let f = build_failure(&ts(
        "tag",
        r#"["a"]"#,
        r#""minimum_should_match_field":"nope""#,
    ));
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "query_shard_exception",
            "failed to find minimum_should_match field [nope]"
        )
    );
    let f = build_failure(&ts("tag", r#"["a"]"#, r#""boost":1"#));
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "illegal_state_exception",
            "No minimum should match has been specified"
        )
    );
    let f = build_failure(&ts(
        "tag",
        r#"["a"]"#,
        r#""minimum_should_match_field":"title""#,
    ));
    assert!(
        f.reason.starts_with("Text fields are not optimised"),
        "{f:?}"
    );
    let f = build_failure(&ts(
        "tag",
        r#"["a"]"#,
        r#""minimum_should_match_field":"plain""#,
    ));
    assert_eq!(
        f.reason,
        "Can't load fielddata on [plain] because fielddata is unsupported on fields of type [long]. Use doc values instead."
    );
    let f = build_failure(&ts(
        "tag",
        r#"["a"]"#,
        r#""minimum_should_match_field":"price""#,
    ));
    assert!(
        f.reason.ends_with("is not supported by this node yet"),
        "{f:?}"
    );
    let many: Vec<String> = (0..=MAX_CLAUSES).map(|i| format!("\"t{i}\"")).collect();
    let terms = format!("[{}]", many.join(","));
    let f = build_failure(&ts("tag", &terms, r#""minimum_should_match_field":"n""#));
    assert_eq!(
        (f.kind, f.reason.as_str()),
        ("too_many_clauses", "maxClauseCount is set to 1024")
    );
    crate::painless_switch::set_for_this_thread(true);
    let f = build_failure(&ts(
        "tag",
        r#"["a"]"#,
        r#""minimum_should_match_script":{"source":"1","lang":"expression"}"#,
    ));
    assert!(
        f.reason.ends_with("is not supported by this node yet"),
        "{f:?}"
    );
}

const DOCS: usize = 40;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("tset", DOCS).segments_of(15).with_texts(1);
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

fn search_with(shard: &OpenShard<Emulator>, query: &str) -> Result<Hits, ShardError> {
    let body = format!(r#"{{"size":100,"query":{query}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
}

fn matched(shard: &OpenShard<Emulator>, query: &str) -> Vec<usize> {
    let hits = search_with(shard, query).unwrap_or_else(|e| panic!("{query}: {e:?}"));
    let mut docs: Vec<usize> = hits
        .hits
        .iter()
        .map(|h| usize::try_from(h.doc).expect("a doc"))
        .collect();
    docs.sort_unstable();
    assert_eq!(hits.total, docs.len() as u64);
    docs
}

/// How many of `terms` document `i`'s text field holds.
fn words_matched(i: usize, terms: &[&str]) -> usize {
    let words = doc_words(i, 0);
    terms
        .iter()
        .filter(|t| words.iter().any(|w| w == *t))
        .count()
}

/// The documents that hold at least `minimum(i)` (and at least one) of `terms`.
fn oracle(terms: &[&str], minimum: impl Fn(usize) -> usize) -> Vec<usize> {
    (0..DOCS)
        .filter(|&i| {
            let n = words_matched(i, terms);
            n >= minimum(i).max(1)
        })
        .collect()
}

#[test]
fn terms_set_matches_documents_holding_their_own_minimum_of_the_terms() {
    let shard = shard();
    // Document `i` holds `n = i`, so documents 0 and 1 need one term and the
    // rest need more than a keyword field holds.
    let tags: Vec<String> = (0..4).map(doc_tag).collect();
    let terms: Vec<&str> = tags.iter().map(String::as_str).collect();
    let q = ts(
        "tag",
        &format!("{terms:?}"),
        r#""minimum_should_match_field":"n""#,
    );
    let want: Vec<usize> = (0..DOCS).filter(|&i| i <= 1 && (i % TAGS) < 4).collect();
    assert_eq!(matched(&shard, &q), want);
    assert_eq!(want, vec![0, 1]);
    // Over a text field holding two words, a minimum of up to two can match.
    let words = ["w1", "w2", "u1", "u7"];
    let q = ts(
        "x0",
        &format!("{words:?}"),
        r#""minimum_should_match_field":"n""#,
    );
    let want = oracle(&words, |i| i);
    assert_eq!(want, vec![1, 2]);
    assert_eq!(matched(&shard, &q), want);
}

#[test]
fn terms_set_takes_a_script_minimum_with_the_number_of_terms() {
    crate::painless_switch::set_for_this_thread(true);
    let shard = shard();
    let words = ["w3", "u8", "w10", "u2", "w16", "u1"];
    let all = ts(
        "x0",
        &format!("{words:?}"),
        r#""minimum_should_match_script":{"source":"params.num_terms - params.less","params":{"less":4}}"#,
    );
    let want = oracle(&words, |_| words.len() - 4);
    assert!(want.contains(&3) && want.len() < DOCS, "{want:?}");
    assert_eq!(matched(&shard, &all), want);
    let by_field = ts(
        "x0",
        &format!("{words:?}"),
        r#""minimum_should_match_script":{"source":"Math.min(params.num_terms, doc['n'].value)"}"#,
    );
    let want = oracle(&words, |i| i.min(words.len()));
    assert_eq!(matched(&shard, &by_field), want);
    // A document matching all its terms scores the sum of their scores, so
    // it scores above one matching fewer.
    let one = ts(
        "x0",
        r#"["w3","u8"]"#,
        r#""minimum_should_match_script":{"source":"1"}"#,
    );
    let hits = search_with(&shard, &one).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(hits.hits.first().map(|h| h.doc), Some(3), "{:?}", hits.hits);
}
