//! Tests of the `boolean` field's queries; compiled only under `#[cfg(test)]`.

use lucene_search::Clause;

use super::{range, term, terms};
use crate::dsl::Value;

fn text(s: &str) -> Value {
    Value::Str(s.into())
}

/// The term a query matches, `Some("*")` for every document with a value,
/// `None` for no document.
fn matched(c: &Clause) -> Option<&'static str> {
    match c {
        Clause::Term(t) if t.term == b"T" => Some("T"),
        Clause::Term(t) if t.term == b"F" => Some("F"),
        Clause::ConstantScore(c) if matches!(*c.inner, Clause::Exists(_)) => Some("*"),
        Clause::MatchNoDocs(_) => None,
        other => panic!("built {other:?}"),
    }
}

#[test]
fn a_value_is_true_or_false_as_a_boolean_or_its_text() {
    for (value, want) in [
        (Value::Bool(true), "T"),
        (text("true"), "T"),
        (Value::Bool(false), "F"),
        (text("false"), "F"),
    ] {
        assert_eq!(
            matched(&term("b", &value).expect("builds")),
            Some(want),
            "{value:?}"
        );
    }
    for bad in [
        text("yes"),
        text("TRUE"),
        Value::Number("1".into()),
        text(""),
    ] {
        let e = term("b", &bad).expect_err("refused");
        assert_eq!(e.kind, "illegal_argument_exception");
        assert_eq!(
            e.reason,
            format!(
                "Can't parse boolean value [{}], expected [true] or [false]",
                bad.text()
            )
        );
    }
}

#[test]
fn terms_match_one_value_both_or_none() {
    let built = |values: &[Value]| matched(&terms("b", values).expect("builds"));
    assert_eq!(built(&[text("true"), Value::Bool(true)]), Some("T"));
    assert_eq!(built(&[Value::Bool(false)]), Some("F"));
    assert_eq!(built(&[text("false"), Value::Bool(true)]), Some("*"));
    assert_eq!(built(&[]), None);
    assert!(terms("b", &[text("no")]).is_err());
}

#[test]
fn a_range_matches_as_false_sorts_before_true() {
    let t = Value::Bool(true);
    let f = Value::Bool(false);
    let built = |from: Option<&Value>, to: Option<&Value>, lo: bool, hi: bool| {
        matched(&range("b", from, to, lo, hi).expect("builds"))
    };
    assert_eq!(built(None, None, false, false), Some("*"));
    assert_eq!(built(Some(&t), Some(&t), true, true), Some("T"));
    assert_eq!(built(Some(&t), Some(&t), false, true), None);
    assert_eq!(built(Some(&t), Some(&f), true, true), None);
    assert_eq!(built(Some(&f), Some(&t), false, false), None);
    assert_eq!(built(Some(&f), Some(&t), false, true), Some("T"));
    assert_eq!(built(Some(&f), Some(&t), true, false), Some("F"));
    assert_eq!(built(Some(&f), None, false, false), Some("T"));
    assert_eq!(built(None, Some(&f), false, true), Some("F"));
    assert!(range("b", Some(&text("x")), None, true, true).is_err());
}
