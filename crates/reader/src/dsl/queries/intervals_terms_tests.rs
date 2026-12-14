//! Tests of the term-expanding `intervals` rules; compiled only under
//! `#[cfg(test)]`.

use std::sync::Arc as StdArc;

use lucene_analysis::Analyzer;
use lucene_search::Clause;
use lucene_search::extended_query::ExtendedQuery;
use lucene_store::page_cache::{PageCache, PageCacheConfig};
use oss_blob::{Emulator, PooledStore, SliceSource};
use oss_mem::{BudgetConfig, BufferPool, MemoryBudget, Pool, SMALL_BUFFER};
use oss_testkit::index::{Spec, blobs, doc_words};

use super::*;
use crate::dsl::queries::More;
use crate::dsl::queries::intervals::Intervals;
use crate::dsl::{Query, parse_chunks};
use crate::mapping::Mapping;
use crate::search::{Hits, search};
use crate::{OpenShard, open_shard};

const MAPPING: &str = r#"{"properties":{"t":{"type":"text"},"u":{"type":"text"},
    "tag":{"type":"keyword"},"off":{"type":"text","index":false},
    "p":{"type":"text","analyzer":"ext_s"}}}"#;

fn parsed(body: &str) -> Result<Intervals, Failure> {
    match parse_chunks([format!(r#"{{"query":{{"intervals":{body}}}}}"#).as_bytes()]) {
        Ok(s) => match s.query {
            Some(Query::More(m)) => match *m {
                More::Intervals(q, _) => Ok(*q),
                other => panic!("{other:?}"),
            },
            other => panic!("parsed {other:?}"),
        },
        Err(e) => Err(e.into_failure()),
    }
}

fn rule(body: &str) -> TermRule {
    match parsed(body).map(|q| q.rule) {
        Ok(Rule::Terms(t)) => *t,
        other => panic!("{body}: {other:?}"),
    }
}

fn refused(body: &str, kind: &str, reason: &str) {
    match parsed(body) {
        Err(f) => {
            let all = format!("{f:?}");
            assert_eq!(f.kind, kind, "{body}: {f:?}");
            assert!(all.contains(reason), "{body}: {f:?}");
        }
        Ok(q) => panic!("{body}: parsed {q:?}"),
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
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let q = parsed(body).expect("parses");
    super::super::intervals_build::build(&cx, &q)
}

/// The built query as Lucene prints it: `field:source`.
fn tree(body: &str) -> String {
    match built(body) {
        Ok(Clause::Extended(e)) => match *e {
            ExtendedQuery::Interval(q) => format!("{}:{}", q.field, q.source),
            other => panic!("{other:?}"),
        },
        other => panic!("{body}: {other:?}"),
    }
}

fn build_failure(body: &str, kind: &str, reason: &str) {
    match built(body) {
        Err(f) => {
            assert_eq!(f.kind, kind, "{body}: {f:?}");
            assert_eq!(f.reason, reason, "{body}: {f:?}");
        }
        Ok(q) => panic!("{body}: built {q:?}"),
    }
}

#[test]
fn each_rule_is_read_with_opensearch_s_defaults() {
    assert_eq!(
        rule(r#"{"t":{"prefix":{"prefix":"Ab"}}}"#),
        TermRule::Prefix {
            prefix: "Ab".into(),
            analyzer: None,
            use_field: None
        }
    );
    assert_eq!(
        rule(
            r#"{"t":{"wildcard":{"pattern":"a*b","analyzer":"standard","use_field":"u","max_expansions":"5"}}}"#
        ),
        TermRule::Wildcard {
            pattern: "a*b".into(),
            analyzer: Some("standard".into()),
            use_field: Some("u".into()),
            max_expansions: Some(5)
        }
    );
    assert_eq!(
        rule(
            r#"{"t":{"regexp":{"pattern":"a.c","flags":"INTERSECTION","flags_value":255,"case_insensitive":true}}}"#
        ),
        TermRule::Regexp {
            pattern: "a.c".into(),
            use_field: None,
            max_expansions: None,
            case_insensitive: true
        }
    );
    // `flags_value` wins over `flags`; an empty `flags` is ALL; a
    // `max_expansions` of 0 or less is none.
    for body in [
        r#"{"t":{"regexp":{"pattern":"a","flags":"","max_expansions":0}}}"#,
        r#"{"t":{"regexp":{"pattern":"a","flags":"ALL","max_expansions":-1}}}"#,
    ] {
        assert_eq!(
            rule(body),
            TermRule::Regexp {
                pattern: "a".into(),
                use_field: None,
                max_expansions: None,
                case_insensitive: false
            },
            "{body}"
        );
    }
    assert_eq!(
        rule(r#"{"t":{"fuzzy":{"term":"abc"}}}"#),
        TermRule::Fuzzy {
            term: "abc".into(),
            prefix_length: 0,
            transpositions: true,
            fuzziness: Fuzziness::AUTO,
            analyzer: None,
            use_field: None
        }
    );
    assert_eq!(
        rule(
            r#"{"t":{"fuzzy":{"term":"abc","prefix_length":1,"transpositions":false,"fuzziness":2}}}"#
        ),
        TermRule::Fuzzy {
            term: "abc".into(),
            prefix_length: 1,
            transpositions: false,
            fuzziness: Fuzziness::Edits(2),
            analyzer: None,
            use_field: None
        }
    );
}

#[test]
fn each_rule_is_refused_with_its_constructing_parser_s_messages() {
    for (rule, required) in [
        ("prefix", "prefix"),
        ("wildcard", "pattern"),
        ("regexp", "pattern"),
        ("fuzzy", "term"),
    ] {
        refused(
            &format!(r#"{{"t":{{"{rule}":{{"use_field":"u"}}}}}}"#),
            "illegal_argument_exception",
            &format!("Required [{required}]"),
        );
        refused(
            &format!(r#"{{"t":{{"{rule}":{{"other":"u"}}}}}}"#),
            "x_content_parse_exception",
            &format!("[{rule}] unknown field [other]"),
        );
        refused(
            &format!(r#"{{"t":{{"{rule}":["a"]}}}}"#),
            "x_content_parse_exception",
            &format!("[{rule}] Expected START_OBJECT but was: START_ARRAY"),
        );
    }
    refused(
        r#"{"t":{"prefix":{"prefix":1}}}"#,
        "x_content_parse_exception",
        "[prefix] prefix doesn't support values of type: VALUE_NUMBER",
    );
    refused(
        r#"{"t":{"wildcard":{"pattern":"a","max_expansions":"x"}}}"#,
        "x_content_parse_exception",
        "[wildcard] failed to parse field [max_expansions]",
    );
    refused(
        r#"{"t":{"fuzzy":{"term":"a","fuzziness":"bad"}}}"#,
        "x_content_parse_exception",
        "[fuzzy] failed to parse field [fuzziness]",
    );
    refused(
        r#"{"t":{"regexp":{"pattern":"a","flags":"INTERSECTION"}}}"#,
        "illegal_argument_exception",
        "a [regexp] interval rule with syntax flags other than [ALL] is not supported by this node yet",
    );
    refused(
        r#"{"t":{"regexp":{"pattern":"a","flags":"ALL","flags_value":1}}}"#,
        "illegal_argument_exception",
        "is not supported by this node yet",
    );
}

#[test]
fn each_rule_builds_lucene_s_multi_term_source() {
    // `prefix` and `wildcard` are normalized by the field's analyzer.
    assert_eq!(
        tree(r#"{"t":{"prefix":{"prefix":"Ab"}}}"#),
        "t:MultiTerm(ab*)"
    );
    assert_eq!(
        tree(r#"{"t":{"wildcard":{"pattern":"A?c*"}}}"#),
        "t:MultiTerm(a?c*)"
    );
    assert_eq!(
        tree(r#"{"t":{"regexp":{"pattern":"a.c"}}}"#),
        "t:MultiTerm(a.c)"
    );
    assert_eq!(
        tree(r#"{"t":{"regexp":{"pattern":"A.c","case_insensitive":true}}}"#),
        "t:MultiTerm(A.c)"
    );
    // `AUTO`: no edit under three characters, one under six.
    assert_eq!(
        tree(r#"{"t":{"fuzzy":{"term":"Ab"}}}"#),
        "t:MultiTerm(ab~0)"
    );
    assert_eq!(
        tree(r#"{"t":{"fuzzy":{"term":"Abcd","fuzziness":"AUTO"}}}"#),
        "t:MultiTerm(abcd~1)"
    );
    // `use_field` reads that field's terms in place of the query's.
    assert_eq!(
        tree(r#"{"t":{"prefix":{"prefix":"a","use_field":"u"}}}"#),
        "t:FIELD(u,MultiTerm(a*))"
    );
    // Inside other rules.
    assert_eq!(
        tree(
            r#"{"t":{"all_of":{"ordered":true,"intervals":[{"prefix":{"prefix":"a"}},{"match":{"query":"b"}}]}}}"#
        ),
        "t:ORDERED(MultiTerm(a*),b)"
    );
}

#[test]
fn each_rule_refuses_what_java_and_this_node_refuse() {
    build_failure(
        r#"{"t":{"wildcard":{"pattern":"a*","max_expansions":2000}}}"#,
        "illegal_argument_exception",
        "maxExpansions [2000] cannot be greater than BooleanQuery.getMaxClauseCount [1024]",
    );
    build_failure(
        r#"{"t":{"regexp":{"pattern":"a","max_expansions":2000}}}"#,
        "illegal_argument_exception",
        "maxExpansions [2000] cannot be greater than BooleanQuery.getMaxClauseCount [1024]",
    );
    // `use_field`'s positions, type and analyzer are the ones checked.
    build_failure(
        r#"{"t":{"prefix":{"prefix":"a","use_field":"off"}}}"#,
        "illegal_argument_exception",
        "Cannot create intervals over field [off] with no positions indexed",
    );
    build_failure(
        r#"{"t":{"fuzzy":{"term":"a","use_field":"tag"}}}"#,
        "illegal_argument_exception",
        "Cannot create intervals over field [tag] with no positions indexed",
    );
    // A pinned field with a `use_field` that is not pinned is served.
    assert_eq!(
        tree(r#"{"p":{"wildcard":{"pattern":"A*","use_field":"t"}}}"#),
        "p:FIELD(t,MultiTerm(a*))"
    );
    build_failure(
        r#"{"t":{"wildcard":{"pattern":"a","use_field":"p"}}}"#,
        "illegal_argument_exception",
        "a term-expanding [intervals] rule on field [p], which pins the analyzer [ext_s] is not supported by this node yet",
    );
    build_failure(
        r#"{"t":{"prefix":{"prefix":"a","analyzer":"keyword"}}}"#,
        "illegal_argument_exception",
        "an [intervals] rule with analyzer [keyword] is not supported by this node yet",
    );
    build_failure(
        r#"{"p":{"prefix":{"prefix":"a"}}}"#,
        "illegal_argument_exception",
        "a term-expanding [intervals] rule on field [p], which pins the analyzer [ext_s] is not supported by this node yet",
    );
    build_failure(
        r#"{"off":{"regexp":{"pattern":"a"}}}"#,
        "illegal_argument_exception",
        "Cannot create intervals over field [off] with no positions indexed",
    );
    // `prefix` names the type; the others check positions only.
    build_failure(
        r#"{"tag":{"prefix":{"prefix":"a"}}}"#,
        "illegal_argument_exception",
        "Can only use interval queries on text fields - not on [tag] which is of type [keyword]",
    );
    build_failure(
        r#"{"tag":{"fuzzy":{"term":"a"}}}"#,
        "illegal_argument_exception",
        "Cannot create intervals over field [tag] with no positions indexed",
    );
    // A pattern that does not parse fails as `RegExp` does.
    let Err(f) = built(r#"{"t":{"regexp":{"pattern":"a["}}}"#) else {
        panic!("built")
    };
    assert_eq!(f.kind, "illegal_argument_exception");
}

const DOCS: usize = 40;

fn shard() -> OpenShard<Emulator> {
    let spec = Spec::new("intervals_terms", DOCS)
        .segments_of(15)
        .with_texts(1);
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
    let body = format!(r#"{{"size":100,"query":{{"intervals":{{"x0":{query}}}}}}}"#);
    let source = parse_chunks([body.as_bytes()]).expect("parses");
    search(shard, "idx", &source, &Analyzer::standard(None))
        .unwrap_or_else(|e| panic!("{query}: {e:?}"))
}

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
fn each_rule_finds_the_documents_holding_its_terms() {
    let shard = shard();
    let q = |body: &str| docs(&hits(&shard, body));
    let w1 = want(|a, _| a.starts_with("w1"));
    assert!(w1.len() > 1, "{w1:?}");
    assert_eq!(q(r#"{"prefix":{"prefix":"W1"}}"#), w1);
    assert_eq!(q(r#"{"wildcard":{"pattern":"w1*"}}"#), w1);
    assert_eq!(q(r#"{"regexp":{"pattern":"w1[0-9]*"}}"#), w1);
    assert_eq!(
        q(r#"{"regexp":{"pattern":"W1[0-9]*","case_insensitive":true}}"#),
        w1
    );
    // One edit from `w12`, a swap of two neighbours counting as one: either
    // word, `w1`, `w2`, `w21`, `w1?`, `w?2` and `u12`.
    let near = |a: &str| {
        matches!(a, "w1" | "w2" | "w21" | "u12")
            || (a.len() == 3 && a.starts_with('w') && (a.starts_with("w1") || a.ends_with('2')))
    };
    assert_eq!(
        q(r#"{"fuzzy":{"term":"w12","fuzziness":1}}"#),
        want(|a, b| near(a) || near(b))
    );
    // A shared first character: `u12` is left out.
    assert_eq!(
        q(r#"{"fuzzy":{"term":"w12","fuzziness":1,"prefix_length":1}}"#),
        want(|a, b| (near(a) && a != "u12") || (near(b) && b != "u12"))
    );
    // `max_expansions` 0 is the default, not a limit of none.
    assert_eq!(
        q(r#"{"wildcard":{"pattern":"w1*","max_expansions":0}}"#),
        w1
    );
    // Without transpositions `w21` is two edits away.
    assert_eq!(
        q(r#"{"fuzzy":{"term":"w12","fuzziness":1,"transpositions":false}}"#),
        want(|a, b| (near(a) && a != "w21") || (near(b) && b != "w21"))
    );
    // In order before the second word.
    assert_eq!(
        q(
            r#"{"all_of":{"ordered":true,"max_gaps":0,"intervals":[{"prefix":{"prefix":"w1"}},{"wildcard":{"pattern":"u?"}}]}}"#
        ),
        want(|a, b| a.starts_with("w1") && b.len() == 2)
    );
}
