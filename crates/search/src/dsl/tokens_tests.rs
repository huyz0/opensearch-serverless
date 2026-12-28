//! Tests of the token recorder and parser; compiled only under `#[cfg(test)]`.

use super::*;
use oss_rest::json::{Limits, Tokenizer};

pub(crate) fn record(doc: &str) -> Recorder {
    let mut rec = Recorder::new(1 << 20);
    let mut t = Tokenizer::new(Limits {
        string_chunk: 4,
        ..Limits::default()
    });
    t.feed(doc.as_bytes(), &mut rec).expect("feeds");
    t.finish(&mut rec).expect("finishes");
    rec
}

#[test]
fn tokens_read_back_with_names_text_and_locations() {
    let rec = record(r#"{"query":{"term":{"tag":"a long string value"}},"n":[1,true,null]}"#);
    let mut p = rec.parser();
    assert_eq!(p.current_token(), None);
    assert_eq!(p.current_name(), None);
    assert_eq!(p.next_token(), Some(Kind::StartObject));
    assert_eq!(p.current_name(), None);
    assert_eq!(p.next_token(), Some(Kind::FieldName));
    assert_eq!((p.text(), p.current_name()), ("query", Some("query")));
    assert_eq!(p.next_token(), Some(Kind::StartObject));
    assert_eq!(p.current_name(), Some("query"));
    p.next_token();
    p.next_token();
    p.next_token();
    assert_eq!(p.next_token(), Some(Kind::String));
    assert_eq!(p.text(), "a long string value", "pieces joined");
    assert_eq!(p.current_name(), Some("tag"));
    assert_eq!(
        p.location(),
        Location {
            line: 1,
            column: 25
        }
    );
    p.next_token();
    assert_eq!(p.current_name(), None, "an end token has no name");
    p.next_token();
    p.next_token();
    assert_eq!(p.text(), "n");
    assert_eq!(p.next_token(), Some(Kind::StartArray));
    assert_eq!(p.next_token(), Some(Kind::Number));
    assert_eq!((p.text(), p.current_name()), ("1", None));
    assert_eq!(p.next_token(), Some(Kind::Bool));
    assert_eq!(p.text(), "true");
    assert_eq!(p.next_token(), Some(Kind::Null));
    assert_eq!(p.text(), "");
    p.next_token();
    p.next_token();
    assert_eq!(p.next_token(), None);
    assert_eq!(p.next_token(), None, "stays past the end");
    assert_eq!(p.location(), Location { line: 1, column: 1 });
}

#[test]
fn skip_children_moves_to_the_matching_end() {
    let rec = record(r#"{"a":{"b":[{"c":{}}],"d":1},"e":2}"#);
    let mut p = rec.parser();
    p.next_token();
    p.next_token();
    p.next_token();
    p.skip_children();
    assert_eq!(p.current_token(), Some(Kind::EndObject));
    p.next_token();
    assert_eq!(p.text(), "e");
    p.skip_children();
    assert_eq!(p.text(), "e", "a field name has no children");
}

#[test]
fn kinds_name_themselves_as_jackson_does() {
    let all = [
        (Kind::StartObject, "START_OBJECT", false),
        (Kind::EndObject, "END_OBJECT", false),
        (Kind::StartArray, "START_ARRAY", false),
        (Kind::EndArray, "END_ARRAY", false),
        (Kind::FieldName, "FIELD_NAME", false),
        (Kind::String, "VALUE_STRING", true),
        (Kind::Number, "VALUE_NUMBER", true),
        (Kind::Bool, "VALUE_BOOLEAN", true),
        (Kind::Null, "VALUE_NULL", true),
    ];
    for (kind, name, value) in all {
        assert_eq!((kind.name(), kind.is_value()), (name, value));
    }
}

#[test]
fn what_a_chunk_can_grow_the_recording_to_is_known_before_it_is_fed() {
    let body =
        br#"{"query":{"bool":{"should":[{"term":{"t":"a"}},{"term":{"t":"bb"}}]}},"size":10}"#;
    for split in 1..body.len() {
        let mut rec = Recorder::new(1 << 16);
        let mut t = Tokenizer::new(Limits::default());
        for chunk in body.chunks(split) {
            let bound = rec.bytes_after(chunk.len());
            t.feed(chunk, &mut rec).expect("feeds");
            assert!(rec.bytes() <= bound, "{} > {bound} at {split}", rec.bytes());
        }
        let bound = rec.bytes_after(0);
        t.finish(&mut rec).expect("finishes");
        assert!(rec.bytes() <= bound);
    }
    let small = Recorder::new(64);
    assert!(small.bytes_after(1 << 20) <= 2 * (64 / TOKEN_BYTES + 1) * TOKEN_BYTES + 128);
}

#[test]
fn the_limit_holds_and_refuses_one_more_token() {
    let doc = r#"{"abc":1}"#;
    let full = record(doc).used();
    let mut at = Recorder::new(full.saturating_sub(TOKEN_BYTES));
    let mut t = Tokenizer::new(Limits::default());
    t.feed(doc.as_bytes(), &mut at).expect("fits exactly");
    let mut over = Recorder::new(full.saturating_sub(TOKEN_BYTES).saturating_sub(1));
    let mut t = Tokenizer::new(Limits::default());
    assert!(matches!(
        t.feed(doc.as_bytes(), &mut over),
        Err(DslError::TooLarge { .. })
    ));
    assert!(record(" ").is_empty());
    assert!(record("{}").bytes() >= 2 * TOKEN_BYTES);
    let mut plain = Recorder::new(100);
    plain.token(Token::Null).expect("a token without location");
    assert_eq!(plain.parser().location(), Location { line: 1, column: 1 });
}

#[test]
fn depth_counts_enclosing_containers_from_the_base() {
    let doc = r#"{"a":[{"b":1}],"c":2}"#;
    let depths = |rec: &Recorder| {
        let mut p = rec.parser();
        let mut out = vec![p.depth()];
        while p.next_token().is_some() {
            out.push(p.depth());
        }
        out
    };
    // before, {, a, [, {, b, 1, }, ], c, 2, }
    let flat = record(doc);
    assert_eq!(depths(&flat), [0, 1, 1, 2, 3, 3, 3, 2, 1, 1, 1, 0]);
    let mut nested = Recorder::nested(1 << 20, 5);
    let mut t = Tokenizer::new(Limits::default());
    t.feed(doc.as_bytes(), &mut nested).expect("feeds");
    t.finish(&mut nested).expect("finishes");
    assert_eq!(depths(&nested), [5, 6, 6, 7, 8, 8, 8, 7, 6, 6, 6, 5]);
    // Past the end, and a clone, keep the count.
    let mut p = flat.parser();
    while p.next_token().is_some() {}
    assert_eq!((p.next_token(), p.depth()), (None, 0));
    let mut q = flat.parser();
    q.next_token();
    q.next_token();
    q.next_token();
    let r = q.clone();
    assert_eq!((q.depth(), r.depth()), (2, 2));
}

#[test]
fn remaining_is_the_limit_less_what_is_held() {
    let rec = record(r#"{"a":1}"#);
    assert_eq!(rec.remaining(), (1 << 20) - rec.used());
    assert_eq!(rec.parser().remaining(), rec.remaining());
    assert_eq!(Recorder::new(100).remaining(), 100 - TOKEN_BYTES);
    assert_eq!(Recorder::new(TOKEN_BYTES - 1).remaining(), 0);
}
