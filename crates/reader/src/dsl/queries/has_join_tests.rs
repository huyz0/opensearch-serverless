//! Tests of the `has_child` and `has_parent` parsers and builder; compiled
//! only under `#[cfg(test)]`. Their matches and scores are tested end to
//! end in crates/node/tests/join_queries.rs.

use lucene_analysis::Analyzer;

use super::*;
use crate::dsl::parse_chunks;
use crate::mapping::Mapping;
use crate::shard_ref::ShardRef;

const JOINED: &str = r#"{"properties":{"j":{"type":"join","eager_global_ordinals":true,"relations":{"question":["answer","faq"],"answer":"vote"}}}}"#;

fn parsed(name: &str, body: &str) -> Result<Query, Failure> {
    parse_chunks([format!(r#"{{"query":{{"{name}":{body}}}}}"#).as_bytes()])
        .map(|s| s.query.expect("a query"))
        .map_err(|e| e.into_failure())
}

fn join(name: &str, body: &str) -> (HasJoin, f32) {
    match parsed(name, body) {
        Ok(Query::More(m)) => match *m {
            More::HasJoin(q, boost) => (*q, boost),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn refusal(name: &str, body: &str) -> (&'static str, String) {
    let f = parsed(name, body).unwrap_err();
    (f.kind, f.reason)
}

fn built(mapping: &str, name: &str, body: &str) -> Result<Clause, Failure> {
    let mapping = Mapping::from_json(mapping).expect("mapping");
    let analyzer = Analyzer::standard(None);
    let cx = QueryContext {
        mapping: &mapping,
        analyzer: &analyzer,
        max_doc: 5,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: Some(ShardRef {
            index: "qa",
            uuid: "u",
            shard: 0,
            ltr: crate::search_ltr::LtrScope::Unresolved,
        }),
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    build_join(&cx, &join(name, body).0)
}

fn late(c: Clause) -> LateJoinQuery {
    match c {
        Clause::Extended(e) => match *e {
            ExtendedQuery::LateJoin(q) => q,
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

// docs/specs/join-queries AC-1
#[test]
fn has_child_is_read_as_java_reads_it() {
    let (q, boost) = join(
        "has_child",
        r#"{"type":"answer","query":{"match_all":{}},"score_mode":"sum","min_children":2,"max_children":"5","ignore_unmapped":"true","boost":2}"#,
    );
    assert_eq!(
        (
            q.child,
            q.ty.as_str(),
            q.score_mode,
            q.min,
            q.max,
            q.ignore_unmapped,
            boost
        ),
        (true, "answer", ScoreMode::Sum, 2, 5, true, 2.0)
    );
    let (q, _) = join(
        "has_child",
        r#"{"type":["a"],"query":{"match_all":{}},"_name":null}"#,
    );
    assert_eq!(
        (q.ty.as_str(), q.score_mode, q.min, q.max),
        ("a", ScoreMode::None, 1, i32::MAX)
    );
    let named = parsed(
        "has_child",
        r#"{"type":"a","query":{"match_all":{}},"_name":"n"}"#,
    );
    assert!(matches!(named, Ok(Query::Named(..))), "{named:?}");
    for (body, reason) in [
        (
            r#"{"query":{"match_all":{}}}"#,
            "[has_child] requires 'type' field",
        ),
        (r#"{"type":"a"}"#, "[has_child] requires 'query' field"),
        (
            r#"{"type":"a","query":{"match_all":{}},"min_children":-1}"#,
            "[has_child] requires non-negative 'min_children' field",
        ),
        (
            r#"{"type":"a","query":{"match_all":{}},"max_children":-1}"#,
            "[has_child] requires non-negative 'max_children' field",
        ),
        (
            r#"{"type":"a","query":{"match_all":{}},"min_children":3,"max_children":2}"#,
            "[has_child] 'max_children' is less than 'min_children'",
        ),
    ] {
        assert_eq!(
            refusal("has_child", body),
            ("illegal_argument_exception", reason.into())
        );
    }
    for (body, key) in [
        (r#"{"type":"a","score":true}"#, "score"),
        (r#"{"type":"a","x":{}}"#, "x"),
        (r#"{"type":"a","x":[1]}"#, "x"),
    ] {
        assert_eq!(
            refusal("has_child", body),
            (
                "parsing_exception",
                format!("[has_child] query does not support [{key}]")
            )
        );
    }
    let (kind, reason) = refusal(
        "has_child",
        r#"{"type":"a","query":{"match_all":{}},"inner_hits":{}}"#,
    );
    assert!(
        reason.contains("[inner_hits] on a [has_child] query"),
        "{kind} {reason}"
    );
}

// docs/specs/join-queries AC-1
#[test]
fn has_parent_is_read_as_java_reads_it() {
    let (q, _) = join(
        "has_parent",
        r#"{"parent_type":"question","query":{"match_all":{}},"score":true}"#,
    );
    assert_eq!(
        (q.child, q.ty.as_str(), q.score_mode),
        (false, "question", ScoreMode::Max)
    );
    let (q, _) = join(
        "has_parent",
        r#"{"parent_type":"q","query":{"match_all":{}},"score":"false"}"#,
    );
    assert_eq!(q.score_mode, ScoreMode::None);
    assert_eq!(
        refusal("has_parent", r#"{"query":{"match_all":{}}}"#),
        (
            "illegal_argument_exception",
            "[has_parent] requires 'parent_type' field".into()
        )
    );
    for (body, key) in [
        (r#"{"type":"q"}"#, "type"),
        (r#"{"parent_type":"q","score_mode":"max"}"#, "score_mode"),
        (r#"{"parent_type":"q","min_children":1}"#, "min_children"),
    ] {
        assert_eq!(
            refusal("has_parent", body),
            (
                "parsing_exception",
                format!("[has_parent] query does not support [{key}]")
            )
        );
    }
}

// docs/specs/join-queries AC-2
#[test]
fn each_side_is_filtered_to_its_relation_and_joined_by_the_parent_id() {
    let q = late(
        built(
            JOINED,
            "has_child",
            r#"{"type":"faq","query":{"match_all":{}},"score_mode":"max","min_children":2}"#,
        )
        .expect("built"),
    );
    assert_eq!(q.join_field, "j#question");
    assert_eq!((q.score_mode, q.min, q.max), (JoinMode::Max, 2, i32::MAX));
    let Clause::Boolean(from) = *q.from_query else {
        panic!("a boolean")
    };
    assert_eq!(from.filter, vec![relation("j", "faq")]);
    assert_eq!(*q.to_query, relation("j", "question"));
    let q = late(
        built(
            JOINED,
            "has_parent",
            r#"{"parent_type":"question","query":{"match_all":{}}}"#,
        )
        .expect("built"),
    );
    assert_eq!(
        (q.join_field.as_str(), q.score_mode, q.min),
        ("j#question", JoinMode::None, 1)
    );
    let Clause::Boolean(from) = *q.from_query else {
        panic!("a boolean")
    };
    assert_eq!(from.filter, vec![relation("j", "question")]);
    let Clause::ConstantScore(to) = *q.to_query else {
        panic!("constant score")
    };
    let Clause::Boolean(any) = *to.inner else {
        panic!("a boolean")
    };
    assert_eq!(
        any.should,
        vec![relation("j", "answer"), relation("j", "faq")]
    );
    for (mode, want) in [
        ("avg", JoinMode::Avg),
        ("min", JoinMode::Min),
        ("none", JoinMode::None),
        ("sum", JoinMode::Total),
    ] {
        let body =
            format!(r#"{{"type":"vote","query":{{"match_all":{{}}}},"score_mode":"{mode}"}}"#);
        let q = late(built(JOINED, "has_child", &body).expect("built"));
        assert_eq!((q.join_field.as_str(), q.score_mode), ("j#answer", want));
    }
}

// docs/specs/join-queries AC-2
#[test]
fn a_missing_join_or_relation_is_a_shard_failure_unless_ignored() {
    let plain = r#"{"properties":{"k":{"type":"keyword"}}}"#;
    let refused = |mapping: &str, name: &str, body: &str| {
        let f = built(mapping, name, body).unwrap_err();
        (f.kind, f.reason)
    };
    let all = r#""query":{"match_all":{}}"#;
    for (mapping, name, body, reason) in [
        (
            plain,
            "has_child",
            format!(r#"{{"type":"answer",{all}}}"#),
            "[has_child] no join field has been configured",
        ),
        (
            plain,
            "has_parent",
            format!(r#"{{"parent_type":"question",{all}}}"#),
            "[has_parent] no join field has been configured",
        ),
        (
            JOINED,
            "has_child",
            format!(r#"{{"type":"question",{all}}}"#),
            "[has_child] join field [j] doesn't hold [question] as a child",
        ),
        (
            JOINED,
            "has_parent",
            format!(r#"{{"parent_type":"faq",{all}}}"#),
            "[has_parent] join field [j] doesn't hold [faq] as a parent",
        ),
    ] {
        assert_eq!(
            refused(mapping, name, &body),
            ("query_shard_exception", reason.into())
        );
        let ignored = body.replacen('{', r#"{"ignore_unmapped":true,"#, 1);
        assert_eq!(
            built(mapping, name, &ignored).expect("built"),
            match_none(),
            "{ignored}"
        );
    }
}

#[test]
fn only_scoped_joins_take_one_nonempty_string_prefix() {
    for (name, relation) in [
        ("scoped_has_child", r#""type":"answer""#),
        ("scoped_has_parent", r#""parent_type":"question""#),
    ] {
        let body = |extra: &str| format!(r#"{{{relation},"query":{{"match_all":{{}}}}{extra}}}"#);
        for invalid in [
            "",
            r#","scope_prefix":"""#,
            r#","scope_prefix":null"#,
            r#","scope_prefix":2"#,
            r#","scope_prefix":true"#,
            r#","scope_prefix":["x"]"#,
            r#","scope_prefix":{}"#,
            r#","scope_prefix":"x","scope_prefix":"y""#,
        ] {
            assert!(refusal(name, &body(invalid)).1.contains("scope_prefix"));
        }
        let valid = body(r#","scope_prefix":"組::""#);
        assert_eq!(
            late(built(JOINED, name, &valid).unwrap()).scope_prefix,
            Some("組::".as_bytes().to_vec())
        );
        assert!(parsed(name.trim_start_matches("scoped_"), &valid).is_err());
    }
}
