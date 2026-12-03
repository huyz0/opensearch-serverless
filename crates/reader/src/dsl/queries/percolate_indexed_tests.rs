//! docs/specs/query-percolate-indexed AC-1 to AC-3 at the parse: an indexed
//! `percolate` document read through the request's host, as `doRewrite`
//! reads it. Compiled only under `#[cfg(test)]`.

// ARITH: test arithmetic on small counters.
#![allow(clippy::arithmetic_side_effects)]

use std::cell::RefCell;

use super::*;
use crate::dsl::queries::More;
use crate::dsl::tokens::{ParseHost, Recorder};
use crate::dsl::{MAX_RECORDED_BYTES, Query, SearchSource};

/// Documents by (index, id, routing) with their versions; counts its gets,
/// keeps the status of a refusal and what it holds charged.
#[derive(Default)]
struct Docs {
    docs: Vec<(
        &'static str,
        &'static str,
        Option<&'static str>,
        &'static str,
        i64,
    )>,
    gets: usize,
    status: Option<u16>,
    held: usize,
}

impl ParseHost for Docs {
    fn reserve(&mut self, bytes: usize) -> Result<(), DslError> {
        self.held += bytes;
        Ok(())
    }

    fn release(&mut self, bytes: usize) {
        self.held -= bytes.min(self.held);
    }

    fn fetch_document(
        &mut self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<(Vec<u8>, i64)>, DslError> {
        self.gets += 1;
        Ok(self
            .docs
            .iter()
            .find(|(i, d, r, ..)| *i == index && *d == id && *r == routing)
            .map(|(.., s, v)| (s.as_bytes().to_vec(), *v)))
    }

    fn refuse(&mut self, status: u16, failure: Failure) -> DslError {
        self.status = Some(status);
        DslError::Failure(failure)
    }
}

fn library() -> Docs {
    Docs {
        docs: vec![
            ("docs", "1", None, r#"{"tag":"a"}"#, 3),
            ("docs", "2", Some("r"), r#"{"tag":"b"}"#, 1),
            ("docs", "bare", None, "", 1),
        ],
        ..Docs::default()
    }
}

/// `query` parsed as a search's query against `docs`.
fn hosted(query: &str, docs: Docs) -> (Result<SearchSource, DslError>, Docs) {
    let body = format!(r#"{{"query":{query}}}"#);
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let mut t = crate::dsl::source::tokenizer();
    t.feed(body.as_bytes(), &mut rec).expect("feeds");
    t.finish(&mut rec).expect("ends");
    let host = RefCell::new(docs);
    let parsed = SearchSource::parse_hosted(&rec, &host);
    (parsed, host.into_inner())
}

fn documents_of(q: &Query) -> Vec<Vec<String>> {
    match q {
        Query::More(m) => match m.as_ref() {
            More::Percolate(p) => vec![p.documents.clone()],
            _ => vec![],
        },
        Query::Bool(b) => b.should.iter().flat_map(documents_of).collect(),
        _ => vec![],
    }
}

fn refusal(query: &str) -> (Option<u16>, Failure) {
    let (parsed, docs) = hosted(query, library());
    (docs.status, parsed.expect_err("refused").into_failure())
}

#[test]
fn an_indexed_document_is_read_once_and_percolated() {
    let p = |id: &str, extra: &str| {
        format!(r#"{{"percolate":{{"field":"q","index":"docs","id":"{id}"{extra}}}}}"#)
    };
    let query = format!(
        r#"{{"bool":{{"should":[{},{},{}]}}}}"#,
        p("1", r#","version":3,"preference":"_local""#),
        p("2", r#","routing":"r","name":"n""#),
        p("1", r#","version":"3""#),
    );
    let (parsed, docs) = hosted(&query, library());
    let source = parsed.expect("parses");
    assert_eq!(
        documents_of(source.query.as_ref().expect("a query")),
        [
            vec![r#"{"tag":"a"}"#.to_owned()],
            vec![r#"{"tag":"b"}"#.to_owned()],
            vec![r#"{"tag":"a"}"#.to_owned()],
        ]
    );
    assert_eq!(docs.gets, 2, "the same document is read once");
    assert_eq!(
        docs.held,
        3 * r#"{"tag":"a"}"#.len(),
        "each copy is charged"
    );
}

#[test]
fn a_missing_conflicting_or_sourceless_document_is_refused_as_java_refuses_it() {
    let (status, f) = refusal(r#"{"percolate":{"field":"q","index":"docs","id":"9"}}"#);
    assert_eq!(status, Some(404));
    assert_eq!(f.kind, "resource_not_found_exception");
    assert_eq!(f.reason, "indexed document [docs/9] couldn't be found");
    // Routed elsewhere, the document is not found.
    let (status, _) = refusal(r#"{"percolate":{"field":"q","index":"docs","id":"2"}}"#);
    assert_eq!(status, Some(404));
    let (status, f) = refusal(r#"{"percolate":{"field":"q","index":"docs","id":"1","version":4}}"#);
    assert_eq!(status, Some(409));
    assert_eq!(f.kind, "version_conflict_engine_exception");
    assert_eq!(
        f.reason,
        "[1]: version conflict, current version [3] is different than the one provided [4]"
    );
    let (status, f) = refusal(r#"{"percolate":{"field":"q","index":"docs","id":"bare"}}"#);
    assert_eq!(status, Some(400));
    assert_eq!(f.kind, "illegal_argument_exception");
    assert_eq!(f.reason, "indexed document [docs/bare] source disabled");
}

#[test]
fn an_id_without_an_index_or_a_bad_version_is_refused_before_any_read() {
    let (parsed, docs) = hosted(r#"{"percolate":{"field":"q","id":"1"}}"#, library());
    let f = parsed.expect_err("refused").into_failure();
    assert_eq!(f.kind, "x_content_parse_exception");
    assert_eq!(
        f.reason,
        "Failed to build [percolate] after last required field arrived"
    );
    assert_eq!(
        f.cause.expect("a cause").reason,
        "[index] is a required argument"
    );
    assert_eq!(docs.gets, 0);
    let (parsed, docs) = hosted(
        r#"{"percolate":{"field":"q","index":"docs","id":"1","version":"x"}}"#,
        library(),
    );
    let f = parsed.expect_err("refused").into_failure();
    assert!(
        f.reason.contains("failed to parse field [version]"),
        "{}",
        f.reason
    );
    assert_eq!(docs.gets, 0);
}

#[test]
fn a_version_or_id_the_get_does_not_take_is_refused_unread_and_any_version_reads() {
    for (extra, reason) in [
        (
            r#""id":"1","version":0"#,
            "Validation Failed: 1: illegal version value [0] for version type [INTERNAL];",
        ),
        (
            r#""id":"9","version":-1"#,
            "Validation Failed: 1: illegal version value [-1] for version type [INTERNAL];",
        ),
        (
            r#""id":"","version":-5"#,
            "Validation Failed: 1: id is missing;2: illegal version value [-5] for version type [INTERNAL];",
        ),
    ] {
        let query = format!(r#"{{"percolate":{{"field":"q","index":"docs",{extra}}}}}"#);
        let (parsed, docs) = hosted(&query, library());
        let f = parsed.expect_err("refused").into_failure();
        assert_eq!(docs.status, Some(400), "{extra}");
        assert_eq!(f.kind, "action_request_validation_exception", "{extra}");
        assert_eq!(f.reason, reason);
        assert_eq!(docs.gets, 0, "{extra}: refused before the get");
    }
    let (parsed, docs) = hosted(
        r#"{"percolate":{"field":"q","index":"docs","id":"1","version":-3}}"#,
        library(),
    );
    let source = parsed.expect("MATCH_ANY reads whatever version is there");
    assert_eq!(
        documents_of(source.query.as_ref().expect("a query")),
        [vec![r#"{"tag":"a"}"#.to_owned()]]
    );
    assert_eq!(docs.gets, 1);
}
