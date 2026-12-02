//! Tests of the `terms` lookup; compiled only under `#[cfg(test)]`.

// ARITH: test arithmetic on small counters; an overflow panics in the test
// build, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use super::*;
use crate::dsl::queries::More;
use crate::dsl::{MAX_RECORDED_BYTES, Query};

/// A host holding documents by (index, id, routing), counting its gets and
/// what it holds charged.
#[derive(Debug, Default)]
struct Docs {
    docs: Vec<(&'static str, &'static str, Option<&'static str>, String)>,
    gets: Vec<(String, String, Option<String>)>,
    limit: Option<usize>,
    held: usize,
    most: usize,
    refuse_get: bool,
}

impl ParseHost for Docs {
    fn reserve(&mut self, bytes: usize) -> Result<(), DslError> {
        if self.limit.is_some_and(|l| self.held + bytes > l) {
            return Err(DslError::illegal("over the reservation"));
        }
        self.held += bytes;
        self.most = self.most.max(self.held);
        Ok(())
    }

    fn release(&mut self, bytes: usize) {
        self.held -= bytes.min(self.held);
    }

    fn fetch_source(
        &mut self,
        index: &str,
        id: &str,
        routing: Option<&str>,
    ) -> Result<Option<Vec<u8>>, DslError> {
        self.gets
            .push((index.into(), id.into(), routing.map(str::to_owned)));
        if self.refuse_get {
            return Err(DslError::illegal("no such index [x]"));
        }
        Ok(self
            .docs
            .iter()
            .find(|(i, d, r, _)| *i == index && *d == id && *r == routing)
            .map(|(.., s)| s.clone().into_bytes()))
    }
}

fn record(body: &str) -> Recorder {
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let mut t = crate::dsl::source::tokenizer();
    t.feed(body.as_bytes(), &mut rec)
        .and_then(|()| t.finish(&mut rec))
        .unwrap_or_else(|e| panic!("not JSON {body}: {e:?}"));
    rec
}

/// `body` parsed against `docs`.
fn hosted(body: &str, docs: Docs) -> (Result<SearchSource, DslError>, Docs) {
    let rec = record(body);
    let host = RefCell::new(docs);
    let parsed = SearchSource::parse_hosted(&rec, &host);
    (parsed, host.into_inner())
}

fn library() -> Docs {
    Docs {
        docs: vec![
            ("users", "2", None, r#"{"followers":["1","3"]}"#.into()),
            ("users", "9", Some("r"), r#"{"a":{"b":[7,8]}}"#.into()),
            ("users", "e", None, String::new()),
        ],
        ..Docs::default()
    }
}

fn terms_of(source: &SearchSource) -> (String, Vec<Value>, f32) {
    match &source.query {
        Some(Query::More(m)) => match &**m {
            More::Terms {
                field,
                values,
                boost,
            } => (field.clone(), values.clone(), *boost),
            other => panic!("not terms: {other:?}"),
        },
        other => panic!("not terms: {other:?}"),
    }
}

fn failure_of(body: &str) -> Failure {
    match hosted(body, library()).0 {
        Err(e) => e.into_failure(),
        Ok(s) => panic!("parsed {s:?}"),
    }
}

fn b64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &b)| n | u32::from(b) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ABC[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// The reason at the end of a failure's chain of causes.
fn innermost(f: &Failure) -> String {
    let mut f = f;
    while let Some(c) = f.cause.as_deref() {
        f = c;
    }
    f.reason.clone()
}

fn s(v: &str) -> Value {
    Value::Str(v.into())
}

#[test]
fn a_lookup_takes_the_values_of_the_document_it_names() {
    let body =
        r#"{"query":{"terms":{"user":{"index":"users","id":"2","path":"followers"},"boost":2}}}"#;
    let (parsed, docs) = hosted(body, library());
    let source = parsed.unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        terms_of(&source),
        ("user".into(), vec![s("1"), s("3")], 2.0)
    );
    assert_eq!(docs.gets, vec![("users".into(), "2".into(), None)]);
    // What the request keeps is the values; the source and its recording
    // went back once they were read.
    assert_eq!(docs.held, footprint(&[s("1"), s("3")]));
    assert!(docs.most > docs.held);
}

#[test]
fn a_lookup_reads_with_its_routing_and_through_nested_paths() {
    let body = r#"{"query":{"terms":{"n":{"index":"users","id":"9","path":"a.b","routing":"r"}}}}"#;
    let (parsed, docs) = hosted(body, library());
    let source = parsed.unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(
        terms_of(&source).1,
        vec![Value::Number("7".into()), Value::Number("8".into())]
    );
    assert_eq!(docs.gets[0].2.as_deref(), Some("r"));
}

#[test]
fn a_missing_document_or_an_empty_source_gives_no_values() {
    for id in ["404", "e"] {
        let body = format!(
            r#"{{"query":{{"terms":{{"user":{{"index":"users","id":"{id}","path":"followers"}}}}}}}}"#
        );
        let (parsed, docs) = hosted(&body, library());
        let source = parsed.unwrap_or_else(|e| panic!("{e:?}"));
        assert_eq!(terms_of(&source).1, Vec::<Value>::new(), "{id}");
        assert_eq!(docs.held, 0);
    }
}

#[test]
fn each_distinct_lookup_is_read_once_and_in_order() {
    let l2 = r#"{"terms":{"u":{"index":"users","id":"2","path":"followers"}}}"#;
    let l9 = r#"{"terms":{"n":{"index":"users","id":"9","path":"a.b","routing":"r"}}}"#;
    let body = format!(r#"{{"query":{{"bool":{{"should":[{l2},{l9},{l2}]}}}}}}"#);
    let (parsed, docs) = hosted(&body, library());
    let source = parsed.unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(docs.gets.len(), 2, "{:?}", docs.gets);
    let Some(Query::Bool(b)) = &source.query else {
        panic!("{:?}", source.query)
    };
    let values: Vec<Vec<Value>> = b
        .should
        .iter()
        .map(|q| match q {
            Query::More(m) => match &**m {
                More::Terms { values, .. } => values.clone(),
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(values[0], values[2]);
    assert_eq!(values[0], vec![s("1"), s("3")]);
    assert_eq!(values[1].len(), 2);
}

#[test]
fn a_body_refused_after_its_lookup_reads_no_document() {
    let body =
        r#"{"query":{"terms":{"user":{"index":"users","id":"2","path":"followers"}}},"size":"x"}"#;
    let (parsed, docs) = hosted(body, library());
    assert!(parsed.is_err());
    assert!(docs.gets.is_empty());
    let body = r#"{"query":{"terms":{"user":{"index":"users","id":"2","path":"followers"},"other":["a"]}}}"#;
    let (parsed, docs) = hosted(body, library());
    let f = parsed.map(|_| ()).err().map(DslError::into_failure);
    assert_eq!(
        f.map(|f| f.reason),
        Some("[terms] query does not support multiple fields".to_owned())
    );
    assert!(docs.gets.is_empty());
}

#[test]
fn a_failed_get_or_a_refused_charge_fails_the_request() {
    let body = r#"{"query":{"terms":{"user":{"index":"users","id":"2","path":"followers"}}}}"#;
    let (parsed, _) = hosted(
        body,
        Docs {
            refuse_get: true,
            ..library()
        },
    );
    assert_eq!(
        parsed.err().map(|e| e.into_failure().reason),
        Some("no such index [x]".to_owned())
    );
    let (parsed, docs) = hosted(
        body,
        Docs {
            limit: Some(64),
            ..library()
        },
    );
    assert_eq!(
        parsed.err().map(|e| e.into_failure().reason),
        Some("over the reservation".to_owned())
    );
    assert_eq!(docs.held, 0);
}

#[test]
fn a_lookup_without_a_host_or_by_query_or_stored_is_refused() {
    let body = r#"{"query":{"terms":{"user":{"index":"users","id":"2","path":"followers"}}}}"#;
    let f = SearchSource::parse(&record(body))
        .err()
        .map(DslError::into_failure);
    assert_eq!(
        f.map(|f| f.reason),
        Some("the [terms] lookup is not supported by this node yet".to_owned())
    );
    let by_query =
        r#"{"query":{"terms":{"u":{"index":"users","path":"p","query":{"match_all":{}}}}}}"#;
    assert_eq!(
        failure_of(by_query).reason,
        "the [terms] lookup by [query] is not supported by this node yet"
    );
    let stored =
        r#"{"query":{"terms":{"u":{"index":"users","id":"2","path":"p","store":"true"}}}}"#;
    assert_eq!(
        failure_of(stored).reason,
        "the [terms] lookup with [store] true is not supported by this node yet"
    );
    let not_stored =
        r#"{"query":{"terms":{"u":{"index":"users","id":"2","path":"followers","store":false}}}}"#;
    assert!(hosted(not_stored, library()).0.is_ok());
}

#[test]
fn a_lookup_refuses_what_opensearch_refuses() {
    let cases = [
        (
            r#"{"index":"users","id":"2","pth":"p"}"#,
            "x_content_parse_exception",
            "[1:50] [terms_lookup] unknown field [pth] did you mean [path]?",
        ),
        (
            r#"{"index":7,"id":"2","path":"p"}"#,
            "x_content_parse_exception",
            "[1:33] [terms_lookup] index doesn't support values of type: VALUE_NUMBER",
        ),
        (
            r#"{"index":"users","id":"2","path":"p","query":"q"}"#,
            "x_content_parse_exception",
            "[1:69] [terms_lookup] query doesn't support values of type: VALUE_STRING",
        ),
        (
            r#"{"index":"users","id":"2","path":"p","routing":null}"#,
            "x_content_parse_exception",
            "[1:71] [terms_lookup] routing doesn't support values of type: VALUE_NULL",
        ),
        (
            r#"{"id":"2"}"#,
            "illegal_argument_exception",
            "Required [index, path]",
        ),
        (
            r#"{"index":"users","id":"2"}"#,
            "illegal_argument_exception",
            "Required [path]",
        ),
        (
            r#"{"index":"users","path":"p"}"#,
            "x_content_parse_exception",
            "Failed to build [terms_lookup] after last required field arrived",
        ),
        (
            r#"{"index":"users","id":"2","path":"p","store":"yes"}"#,
            "x_content_parse_exception",
            "[1:69] [terms_lookup] failed to parse field [store]",
        ),
    ];
    let mut wrong = Vec::new();
    for (lookup, kind, reason) in cases {
        let body = format!(r#"{{"query":{{"terms":{{"u":{lookup}}}}}}}"#);
        let f = failure_of(&body);
        if (f.kind, f.reason.as_str()) != (kind, reason) {
            wrong.push((lookup, f.kind, f.reason));
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    let f = failure_of(r#"{"query":{"terms":{"u":{"index":"users","path":"p"}}}}"#);
    assert_eq!(
        f.cause.map(|c| c.reason),
        Some(
            "[terms] query lookup element requires specifying either the id or the query."
                .to_owned()
        )
    );
}

#[test]
fn both_an_id_and_a_query_are_refused_once_the_fourth_argument_arrives() {
    // Built as the query arrives: the unknown field after it is never read.
    let body =
        r#"{"query":{"terms":{"u":{"index":"users","id":"2","path":"p","query":{},"nope":1}}}}"#;
    let f = failure_of(body);
    assert_eq!(
        (f.reason.as_str(), f.cause.map(|c| c.reason)),
        (
            "Failed to build [terms_lookup] after last required field arrived",
            Some("[terms] query lookup element cannot specify both id and query.".to_owned())
        )
    );
    // A repeated argument counts too, and the query check then passes.
    let body = r#"{"query":{"terms":{"u":{"index":"users","index":"users","id":"2","path":"followers"}}}}"#;
    assert!(hosted(body, library()).0.is_ok());
}

#[test]
fn a_lookup_in_a_wrapper_is_read_like_any_other() {
    let inner = r#"{"terms":{"user":{"index":"users","id":"2","path":"followers"}}}"#;
    let encoded = b64(inner.as_bytes());
    let body = format!(r#"{{"query":{{"wrapper":{{"query":"{encoded}"}}}}}}"#);
    let (parsed, docs) = hosted(&body, library());
    let source = parsed.unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(terms_of(&source).1, vec![s("1"), s("3")]);
    assert_eq!(docs.gets.len(), 1);
}

#[test]
fn a_request_reads_at_most_its_bound_of_lookups() {
    let one = |i: usize| format!(r#"{{"terms":{{"u":{{"index":"i","id":"{i}","path":"p"}}}}}}"#);
    let many = |n: usize| {
        let clauses: Vec<String> = (0..n).map(one).collect();
        format!(
            r#"{{"query":{{"bool":{{"should":[{}]}}}}}}"#,
            clauses.join(",")
        )
    };
    let (parsed, docs) = hosted(&many(MAX_LOOKUPS), Docs::default());
    assert!(parsed.is_ok(), "{parsed:?}");
    assert_eq!(docs.gets.len(), MAX_LOOKUPS);
    let (parsed, docs) = hosted(&many(MAX_LOOKUPS + 1), Docs::default());
    assert_eq!(
        parsed.err().map(|e| innermost(&e.into_failure())),
        Some(
            "more than [1024] distinct [terms] lookups in one request is not supported by this node yet"
                .to_owned()
        )
    );
    assert!(docs.gets.is_empty());
    // Repeats of one lookup are one read, however many.
    // Two bools of 600, under the 1,024-clause limit each.
    let half: Vec<String> = (0..600).map(|_| one(7)).collect();
    let inner = format!(r#"{{"bool":{{"should":[{}]}}}}"#, half.join(","));
    let body = format!(r#"{{"query":{{"bool":{{"should":[{inner},{inner}]}}}}}}"#);
    let (parsed, docs) = hosted(&body, Docs::default());
    assert!(parsed.is_ok(), "{parsed:?}");
    assert_eq!(docs.gets.len(), 1);
}

fn extracted(source: &str, path: &str) -> Vec<Value> {
    values_at(
        source.as_bytes(),
        path,
        Recorder::new(MAX_LOOKUP_RECORDED_BYTES),
    )
    .unwrap_or_else(|e| panic!("{source}: {e:?}"))
}

#[test]
fn values_are_read_as_extract_raw_values_reads_the_filtered_source() {
    let n = |v: &str| Value::Number(v.into());
    let cases: [(&str, &str, Vec<Value>); 19] = [
        (r#"{"a":"x"}"#, "a", vec![s("x")]),
        (
            r#"{"a":[1,null,[2,[3]],true]}"#,
            "a",
            vec![n("1"), n("2"), n("3"), Value::Bool(true)],
        ),
        (
            r#"{"a":[{"b":1},{"b":[2,3]},{"c":4}]}"#,
            "a.b",
            vec![n("1"), n("2"), n("3")],
        ),
        // A dotted key stands for its pieces; the shortest present one wins.
        (r#"{"a.b":5}"#, "a.b", vec![n("5")]),
        (r#"{"a.b":5,"a":{"b":6}}"#, "a.b", vec![n("6")]),
        (r#"{"a":null,"a.b":5}"#, "a.b", vec![n("5")]),
        // The last of a repeated key wins; a null last falls through.
        (r#"{"a":1,"a":2}"#, "a", vec![n("2")]),
        (r#"{"a":{"b":1},"a":null,"a.b":3}"#, "a.b", vec![n("3")]),
        // A scalar short of the path's end is not there, nor an object at it.
        (r#"{"a":[1,{"b":2}]}"#, "a.b", vec![n("2")]),
        (r#"{"a":1}"#, "a.b", vec![]),
        (r#"{"a":{"b":{"c":1}}}"#, "a.b", vec![]),
        (r#"{"x":1}"#, "a", vec![]),
        // A shorter key the source filter drops does not hide a longer one.
        (r#"{"a":5,"a.b":7}"#, "a.b", vec![n("7")]),
        (r#"{"a":{"x":1},"a.b":[2]}"#, "a.b", vec![n("2")]),
        (r#"{"a":{},"a.b":3}"#, "a.b", vec![n("3")]),
        (r#"{"a":[],"a.b":4}"#, "a.b", vec![n("4")]),
        (r#"{"a":[1],"a.b":5}"#, "a.b", vec![n("5")]),
        // A null at the path's end is kept, so the shorter key stays.
        (r#"{"a":{"b":null},"a.b":5}"#, "a.b", vec![]),
        // The filter reads the path as written: trailing dots match nothing.
        (r#"{"a":{"b":1}}"#, "a.b..", vec![]),
    ];
    for (source, path, want) in cases {
        assert_eq!(extracted(source, path), want, "{source} at {path}");
    }
}

#[test]
fn a_path_splits_as_java_splits_it() {
    assert_eq!(elements(""), vec![""]);
    assert_eq!(elements("a.b"), vec!["a", "b"]);
    assert_eq!(elements("a..b"), vec!["a", "", "b"]);
    assert_eq!(elements("a.b.."), vec!["a", "b"]);
    assert!(elements("..").is_empty());
    assert_eq!(extracted(r#"{"":1}"#, ""), vec![Value::Number("1".into())]);
    assert_eq!(extracted(r#"{"a.":1}"#, "a..b"), Vec::<Value>::new());
    assert_eq!(
        extracted(r#"{"a.":{"b":1}}"#, "a..b"),
        vec![Value::Number("1".into())]
    );
    assert_eq!(extracted(r#"{"a":1}"#, ".."), Vec::<Value>::new());
}

#[test]
fn a_source_that_is_not_json_or_too_large_is_refused() {
    let refused = |source: &[u8], limit: usize| {
        values_at(source, "a", Recorder::new(limit))
            .err()
            .map(|e| e.into_failure().reason)
    };
    assert_eq!(
        refused(b"[1]", MAX_LOOKUP_RECORDED_BYTES),
        Some("a [terms] lookup of a document whose source is not JSON is not supported by this node yet".to_owned())
    );
    assert_eq!(
        refused(br#"{"a":"0123456789"}"#, 64),
        Some(format!(
            "a [terms] lookup of a document over [{MAX_LOOKUP_RECORDED_BYTES}] recorded bytes is not supported by this node yet"
        ))
    );
    assert!(refused(br#"{"a":"0123456789"}"#, 256).is_none());
}
