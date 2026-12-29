//! Tests of the `parent_id` query's parser and builder; compiled only
//! under `#[cfg(test)]`. Its matches and scores are tested end to end in
//! crates/node/tests/it/join.rs.

use lucene_analysis::Analyzer;

use super::*;
use crate::dsl::Query;
use crate::dsl::parse_chunks;
use crate::mapping::Mapping;
use crate::shard_ref::ShardRef;

const JOINED: &str = r#"{"properties":{"j":{"type":"join","eager_global_ordinals":true,"relations":{"question":["answer","faq"],"answer":"vote"}}}}"#;

fn parsed(body: &str) -> Result<Query, Failure> {
    parse_chunks([format!(r#"{{"query":{{"parent_id":{body}}}}}"#).as_bytes()])
        .map(|s| s.query.expect("a query"))
        .map_err(|e| e.into_failure())
}

fn pid(body: &str) -> (ParentId, f32) {
    match parsed(body) {
        Ok(Query::More(m)) => match *m {
            More::ParentId(q, boost) => (*q, boost),
            other => panic!("{other:?}"),
        },
        other => panic!("{other:?}"),
    }
}

fn built(mapping: &str, body: &str) -> Result<Clause, Failure> {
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
    build(&cx, &pid(body).0)
}

// docs/specs/field-join AC-3
#[test]
fn the_query_is_read_as_java_reads_it() {
    let (q, boost) = pid(r#"{"type":"answer","id":7,"ignore_unmapped":"true","boost":2}"#);
    assert_eq!(
        q,
        ParentId {
            ty: Some("answer".into()),
            id: Some("7".into()),
            ignore_unmapped: true,
        }
    );
    assert_eq!(boost, 2.0);
    let named = parsed(r#"{"type":"a","id":"1","_name":"n"}"#).expect("named");
    assert!(matches!(named, Query::Named(..)), "{named:?}");
    for (body, key) in [
        (r#"{"type":"a","x":1}"#, "x"),
        (r#"{"type":"a","id":{"v":1}}"#, "id"),
        (r#"{"type":null,"id":"1"}"#, "type"),
    ] {
        let f = parsed(body).unwrap_err();
        assert_eq!(
            (f.kind, f.reason.as_str()),
            (
                "parsing_exception",
                format!("[parent_id] query does not support [{key}]").as_str()
            )
        );
    }
}

// docs/specs/field-join AC-3
#[test]
fn the_child_s_parent_id_term_is_filtered_to_its_relation() {
    let Ok(Clause::Boolean(b)) = built(JOINED, r#"{"type":"vote","id":"a1"}"#) else {
        panic!("a boolean");
    };
    assert_eq!(b.must, vec![Clause::Term(TermQuery::new("j#answer", "a1"))]);
    assert_eq!(b.filter, vec![Clause::Term(TermQuery::new("j", "vote"))]);
    assert!(b.should.is_empty() && b.must_not.is_empty());
    let refusal = |mapping: &str, body: &str| {
        let f = built(mapping, body).unwrap_err();
        (f.kind, f.reason)
    };
    assert_eq!(
        refusal(JOINED, r#"{"type":"question","id":"1"}"#),
        (
            "query_shard_exception",
            "[parent_id] no relation found for child [question]".into()
        )
    );
    let plain = r#"{"properties":{"k":{"type":"keyword"}}}"#;
    assert_eq!(
        refusal(plain, r#"{"type":"answer","id":"1"}"#),
        (
            "query_shard_exception",
            "[parent_id] no join field found for index [qa]".into()
        )
    );
    for (mapping, body) in [
        (
            plain,
            r#"{"type":"answer","id":"1","ignore_unmapped":true}"#,
        ),
        (JOINED, r#"{"type":"nope","id":"1","ignore_unmapped":true}"#),
        (JOINED, r#"{"id":"1","ignore_unmapped":true}"#),
    ] {
        assert_eq!(built(mapping, body).expect("built"), match_none(), "{body}");
    }
}
