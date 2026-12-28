//! Tests of the `wrapper` query; compiled only under `#[cfg(test)]`.

// ARITH: test arithmetic on small fixed inputs and counters; an overflow
// panics in the test build, which fails it as it should.
#![allow(clippy::arithmetic_side_effects)]

use super::*;
use crate::dsl::tokens::ParseHost;
use crate::dsl::values::Value;
use crate::dsl::{MAX_RECORDED_BYTES, SearchSource, parse_chunks};
use crate::failure::Meta;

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

/// A reservation that counts what it holds, refusing past `limit`.
#[derive(Debug, Default)]
struct Counting {
    limit: usize,
    held: usize,
    most: usize,
    calls: usize,
}

impl ParseHost for Counting {
    fn reserve(&mut self, bytes: usize) -> Result<(), DslError> {
        self.calls += 1;
        if self.held + bytes > self.limit {
            return Err(DslError::illegal("over the reservation"));
        }
        self.held += bytes;
        self.most = self.most.max(self.held);
        Ok(())
    }

    fn release(&mut self, bytes: usize) {
        self.held -= bytes.min(self.held);
    }
}

/// `body` parsed with a reservation of `limit` bytes, and what it charged.
fn parse_with(body: &str, limit: usize) -> (Result<SearchSource, DslError>, Counting) {
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let mut t = crate::dsl::source::tokenizer();
    if let Err(e) = t
        .feed(body.as_bytes(), &mut rec)
        .and_then(|()| t.finish(&mut rec))
    {
        return (Err(e), Counting::default());
    }
    let charge = std::cell::RefCell::new(Counting {
        limit,
        ..Counting::default()
    });
    let parsed = SearchSource::parse_hosted(&rec, &charge);
    (parsed, charge.into_inner())
}

fn parse(body: &str) -> Result<SearchSource, DslError> {
    let (parsed, charge) = parse_with(body, usize::MAX);
    assert_eq!(charge.held, 0, "everything charged is given back");
    parsed
}

fn query(body: &str) -> Option<Query> {
    match parse(body) {
        Ok(s) => s.query,
        Err(e) => panic!("refused {body}: {e:?}"),
    }
}

fn failure(body: &str) -> Failure {
    match parse(body) {
        Err(e) => e.into_failure(),
        Ok(s) => panic!("parsed {s:?}"),
    }
}

fn wrapped(inner: &str) -> String {
    format!(
        r#"{{"query":{{"wrapper":{{"query":"{}"}}}}}}"#,
        b64(inner.as_bytes())
    )
}

#[test]
fn a_wrapper_is_the_query_it_holds() {
    let inner = r#"{"term":{"user":{"value":"kimchy","boost":2}}}"#;
    let direct = query(&format!(r#"{{"query":{inner}}}"#));
    assert!(direct.is_some());
    assert_eq!(query(&wrapped(inner)), direct);
    assert_eq!(
        query(&wrapped(r#"{"term":{"user":"x"}}"#)),
        Some(Query::Term {
            field: "user".into(),
            value: Value::Str("x".into()),
            boost: 1.0,
        })
    );
}

#[test]
fn a_wrapper_nests_inside_other_queries_and_other_wrappers() {
    let inner = r#"{"bool":{"filter":[{"term":{"a":"b"}}],"_name":"n"}}"#;
    let once = wrapped(inner);
    let held = once
        .strip_prefix(r#"{"query":"#)
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or_default();
    let twice = wrapped(held);
    let direct = query(&format!(r#"{{"query":{inner}}}"#));
    assert_eq!(query(&twice), direct);
    let in_bool = format!(r#"{{"query":{{"bool":{{"must":[{held}]}}}}}}"#);
    let direct_bool = query(&format!(r#"{{"query":{{"bool":{{"must":[{inner}]}}}}}}"#));
    assert_eq!(query(&in_bool), direct_bool);
}

#[test]
fn a_wrapper_refuses_what_opensearch_refuses() {
    let f = failure(r#"{"query":{"wrapper":{}}}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        ("parsing_exception", "[wrapper] query malformed")
    );
    let f = failure(r#"{"query":{"wrapper":{"boost":1}}}"#);
    assert_eq!(
        f.reason,
        "[wrapper] query malformed, expected `query` but was boost"
    );
    let f = failure(r#"{"query":{"wrapper":{"query":{"term":{"a":"b"}}}}}"#);
    assert_eq!(f.kind, "json_parse_exception");
    assert_eq!(
        f.reason,
        "Current token (START_OBJECT) not VALUE_STRING or VALUE_EMBEDDED_OBJECT, can not access as binary"
    );
    for (value, name) in [
        ("1", "VALUE_NUMBER_INT"),
        ("1.5", "VALUE_NUMBER_FLOAT"),
        ("true", "VALUE_TRUE"),
        ("false", "VALUE_FALSE"),
        ("null", "VALUE_NULL"),
        ("[]", "START_ARRAY"),
    ] {
        let f = failure(&format!(r#"{{"query":{{"wrapper":{{"query":{value}}}}}}}"#));
        assert_eq!(
            f.reason,
            format!(
                "Current token ({name}) not VALUE_STRING or VALUE_EMBEDDED_OBJECT, can not access as binary"
            )
        );
    }
    let f = failure(r#"{"query":{"wrapper":{"query":""}}}"#);
    assert_eq!(
        (f.kind, f.reason.as_str()),
        (
            "illegal_argument_exception",
            "query source text cannot be null or empty"
        )
    );
    let held = b64(br#"{"match_all":{}}"#);
    let f = failure(&format!(
        r#"{{"query":{{"wrapper":{{"query":"{held}","boost":2}}}}}}"#
    ));
    assert_eq!(
        f.reason,
        "[wrapper] malformed query, expected [END_OBJECT] but found [FIELD_NAME]"
    );
}

#[test]
fn a_wrapper_that_is_not_base64_or_not_json_is_refused() {
    for bad in ["abc", "ab!d", "a===", "ab=d", "ab c"] {
        let f = failure(&format!(r#"{{"query":{{"wrapper":{{"query":"{bad}"}}}}}}"#));
        assert_eq!(
            f.reason, "[wrapper] failed to decode [query] as base64",
            "{bad}"
        );
    }
    let f = failure(&format!(
        r#"{{"query":{{"wrapper":{{"query":"{}"}}}}}}"#,
        b64(b"---\nterm: {}")
    ));
    assert_eq!(
        f.reason,
        "a [wrapper] query source that is not JSON is not supported by this node yet"
    );
}

#[test]
fn errors_inside_the_held_query_are_its_own() {
    let f = failure(&wrapped(r#"{"term":{"a":"b","c":"d"}}"#));
    let direct = failure(r#"{"query":{"term":{"a":"b","c":"d"}}}"#);
    assert_eq!((f.kind, &f.reason), (direct.kind, &direct.reason));
    // Its location is in the held source, as OpenSearch's parser of it gives.
    assert_eq!(f.meta, vec![("line", Meta::Int(1)), ("col", Meta::Int(22))]);
    let f = failure(&wrapped(r#"{"nope":{}}"#));
    assert!(f.reason.starts_with("unknown query [nope]"), "{f:?}");
    let f = failure(&wrapped(r#"{"term":{"a":"b"}} trailing"#));
    assert_eq!(f.kind, "json_parse_exception");
}

/// What `source` takes recorded on its own.
fn recorded(source: &[u8]) -> usize {
    let mut rec = Recorder::new(MAX_RECORDED_BYTES);
    let mut t = crate::dsl::source::tokenizer();
    t.feed(source, &mut rec).unwrap_or_else(|e| panic!("{e:?}"));
    t.finish(&mut rec).unwrap_or_else(|e| panic!("{e:?}"));
    MAX_RECORDED_BYTES - rec.remaining()
}

#[test]
fn a_held_query_is_recorded_within_what_the_request_has_left() {
    let source = br#"{"term":{"field":"value"}}"#;
    // The last token needs no room kept for one after it.
    let fits = recorded(source) - crate::dsl::tokens::TOKEN_BYTES;
    let at = |limit| parse_source(source, Recorder::nested(limit, 0), 0, None);
    assert!(at(fits).is_ok());
    assert!(matches!(at(fits - 1), Err(DslError::TooLarge { .. })));
    // Through a body, the limit is what the body's own recording left.
    let mut rec = Recorder::new(256);
    let mut t = crate::dsl::source::tokenizer();
    t.feed(br#"{"a":1}"#, &mut rec)
        .unwrap_or_else(|e| panic!("{e:?}"));
    t.finish(&mut rec).unwrap_or_else(|e| panic!("{e:?}"));
    assert_eq!(rec.parser().remaining(), 256 - recorded(br#"{"a":1}"#));
}

#[test]
fn a_held_query_nests_no_deeper_than_one_body_may() {
    let deep = Limits::default().max_depth;
    // `levels` containers: an unknown query whose value nests arrays.
    let source = |levels: usize| {
        format!(
            r#"{{"x":{}{}}}"#,
            "[".repeat(levels - 1),
            "]".repeat(levels - 1)
        )
        .into_bytes()
    };
    let at = |levels: usize, depth: usize| {
        parse_source(
            &source(levels),
            Recorder::nested(MAX_RECORDED_BYTES, depth),
            depth,
            None,
        )
    };
    // Exactly the depth left: the parser sees it (and refuses the query).
    assert!(matches!(at(10, deep - 10), Err(DslError::Failure(_))));
    // One level more is the tokenizer's refusal.
    assert!(matches!(at(11, deep - 10), Err(DslError::Json(_))));
    assert!(matches!(at(1, deep), Err(DslError::Json(_))));
    // Through a body: the wrapper's string sits three containers deep.
    let body = |levels: usize| {
        format!(
            r#"{{"query":{{"wrapper":{{"query":"{}"}}}}}}"#,
            b64(&source(levels))
        )
    };
    assert!(matches!(parse(&body(deep - 3)), Err(DslError::Failure(_))));
    assert!(matches!(parse(&body(deep - 2)), Err(DslError::Json(_))));
}

#[test]
fn a_held_query_is_charged_before_it_is_recorded_and_given_back_after() {
    let inner = r#"{"terms":{"f":[1,2,3,4,5,6,7,8]}}"#;
    let (parsed, charge) = parse_with(&wrapped(inner), usize::MAX);
    assert!(parsed.is_ok());
    let text = b64(inner.as_bytes()).len();
    let decoded = text / 4 * 3;
    let fresh = Recorder::new(MAX_RECORDED_BYTES);
    assert_eq!(charge.most, decoded + fresh.bytes_after(decoded));
    assert!(charge.most >= recorded(inner.as_bytes()));
    assert_eq!((charge.held, charge.calls), (0, 1));
    // A wrapper inside a wrapper is charged on top of the one holding it.
    let held = wrapped(inner);
    let held = &held[r#"{"query":"#.len()..held.len() - 1];
    let (parsed, twice) = parse_with(&wrapped(held), usize::MAX);
    assert!(parsed.is_ok());
    assert_eq!((twice.calls, twice.held), (2, 0));
    assert!(twice.most > charge.most);
    // A reservation refused is the answer, and nothing more is charged.
    let (parsed, refused) = parse_with(&wrapped(inner), charge.most - 1);
    assert_eq!(
        parsed.map(|_| ()).map_err(|e| e.into_failure().reason),
        Err("over the reservation".to_owned())
    );
    assert_eq!((refused.held, refused.calls), (0, 1));
    // A parse with nothing to charge refuses the wrapper.
    let f = parse_chunks([wrapped(inner).as_bytes()]).map_err(|e| e.into_failure().reason);
    assert_eq!(
        f.map(|_| ()),
        Err("the [wrapper] query here is not supported by this node yet".to_owned())
    );
}

#[test]
fn base64_decodes_padded_text_as_jackson_does() {
    for bytes in [&b""[..], b"a", b"ab", b"abc", b"abcd", &[0, 255, 128, 7, 9]] {
        assert_eq!(base64_decode(b64(bytes).as_bytes()).as_deref(), Some(bytes));
    }
    // Blanks between groups are skipped, as a MIME encoder's line breaks.
    assert_eq!(
        base64_decode(b" YWJj\r\nZA==\n").as_deref(),
        Some(&b"abcd"[..])
    );
    assert_eq!(base64_decode(b"YWJjZA==\t").as_deref(), Some(&b"abcd"[..]));
    // A padded group may be followed by more, as Jackson reads on.
    assert_eq!(base64_decode(b"YQ==YQ==").as_deref(), Some(&b"aa"[..]));
    // Not inside a group, not without padding, not a stray `=`.
    assert_eq!(base64_decode(b"YW Jj"), None);
    assert_eq!(base64_decode(b"YQ"), None);
    assert_eq!(base64_decode(b"Y==="), None);
    assert_eq!(base64_decode(b"YQ=a"), None);
    assert_eq!(base64_decode(b"=QQQ"), None);
    assert_eq!(base64_decode(b"Y-Q="), None);
}

/// A held query's depth counts the containers around the wrapper, so a
/// wrapper cannot carry a query past the query depth limit.
#[test]
fn a_held_query_counts_toward_the_query_depth_limit() {
    let nested = |levels: usize| {
        let mut q = r#"{"term":{"f":"a"}}"#.to_owned();
        for _ in 0..levels {
            q = format!(r#"{{"constant_score":{{"filter":{q}}}}}"#);
        }
        q
    };
    let held = |levels: usize| {
        let (parsed, _) = parse_with(&wrapped(&nested(levels)), usize::MAX);
        parsed.map_err(|e| format!("{:?}", e.into_failure()))
    };
    // The held body's root is 4 deep and each level adds 2: 62 levels put
    // the term at exactly 128.
    assert!(held(62).is_ok());
    let e = held(63).expect_err("refused");
    assert!(e.contains("past this node's limit of [128]"), "{e}");
}
