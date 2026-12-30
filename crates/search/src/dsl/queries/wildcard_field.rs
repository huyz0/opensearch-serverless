//! Term-level queries on a `wildcard` field: each is a `SubstringQuery`
//! over the field's trigram doc values (`WildcardFieldMapper`), constant-scored.

use lucene_search::extended_query::{ExtendedQuery, SubstringKind, SubstringQuery};
use lucene_search::query::FieldExistsQuery;
use lucene_search::{BooleanQuery, Clause, ConstantScoreQuery};

use crate::dsl::bool_query::MAX_CLAUSES;
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, field_type, match_none};
use crate::mapping::FieldType;

/// Which term-level query reaches the field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Op {
    /// `term` and `match`: the whole value.
    Term,
    /// `prefix`: stock builds `wildcardQuery(value + "*")`, the value unescaped.
    Prefix,
    /// `wildcard`.
    Wildcard,
    /// `regexp`.
    Regexp,
}

/// Whether `field` is a mapped `wildcard` field.
pub(crate) fn is_wildcard(cx: &QueryContext<'_>, field: &str) -> Result<bool, Failure> {
    Ok(matches!(field_type(cx, field)?, Some(FieldType::Wildcard)))
}

/// `value` as the field's normalizer would write it: lower-cased under a `lowercase`
/// normalizer, else unchanged. A pattern is lower-cased whole, as stock does.
pub(crate) fn normalised<'v>(
    cx: &QueryContext<'_>,
    field: &str,
    value: &'v str,
) -> Result<std::borrow::Cow<'v, str>, Failure> {
    Ok(match cx.field(field)? {
        Some(f) if f.fetch.lowercase => oss_doc::lowercase::simple(value).into(),
        _ => value.into(),
    })
}

fn constant(inner: Clause) -> Clause {
    // ALLOC: one box a constant-score query.
    Clause::ConstantScore(Box::new(ConstantScoreQuery::new(inner, 1.0)))
}

/// The query `op` of `value` on the `wildcard` field `field`, in either case
/// when `insensitive`. A pattern that matches every value is an exists query.
pub(crate) fn build(
    field: &str,
    op: Op,
    value: &str,
    insensitive: bool,
) -> Result<Clause, Failure> {
    build_with_flags(field, op, value, insensitive, lucene_codecs::regexp::ALL)
}

/// A `regexp` of `value` on `field`, its operators read under `flags`.
pub(crate) fn build_regexp(field: &str, value: &str, flags: u32) -> Result<Clause, Failure> {
    build_with_flags(field, Op::Regexp, value, false, flags)
}

fn build_with_flags(
    field: &str,
    op: Op,
    value: &str,
    insensitive: bool,
    flags: u32,
) -> Result<Clause, Failure> {
    let pattern = if op == Op::Prefix {
        // ALLOC: one pattern a query, bounded by the request body.
        format!("{value}*")
    } else {
        // ALLOC: one pattern a query, bounded by the request body.
        value.to_owned()
    };
    // Stock matches nothing for an empty `term` or `wildcard` pattern (an empty
    // `regexp` matches the empty value, and an empty `prefix` is `*`).
    if pattern.is_empty() && matches!(op, Op::Term | Op::Wildcard) {
        return Ok(match_none());
    }
    let kind = match op {
        Op::Term => SubstringKind::Exact,
        Op::Prefix | Op::Wildcard => SubstringKind::Wildcard,
        Op::Regexp => SubstringKind::Regexp,
    };
    let everything = match kind {
        SubstringKind::Wildcard => !pattern.is_empty() && pattern.chars().all(|c| c == '*'),
        SubstringKind::Regexp => pattern == ".*",
        _ => false,
    };
    if everything {
        return Ok(constant(Clause::Exists(FieldExistsQuery::new(field))));
    }
    let q = SubstringQuery::with_regexp_flags(field, kind, pattern, insensitive, flags).map_err(
        |e| {
            // ALLOC: error path; one message.
            Failure::plain("illegal_argument_exception", e.to_string())
        },
    )?;
    let q = match oss_doc::substring_reserve::query() {
        Some(reserve) => q.with_reserve(reserve),
        None => q,
    };
    // ALLOC: one box a substring query.
    Ok(constant(Clause::Extended(Box::new(
        ExtendedQuery::Substring(q),
    ))))
}

/// A `terms` query: the exact values, as a disjunction bounded by the clause cap.
pub(crate) fn terms<'a>(
    field: &str,
    values: impl ExactSizeIterator<Item = &'a str>,
) -> Result<Clause, Failure> {
    if values.len() > MAX_CLAUSES {
        return Err(Failure::plain(
            "too_many_clauses",
            // ALLOC: error path; one message.
            format!("maxClauseCount is set to {MAX_CLAUSES}"),
        ));
    }
    let mut q = BooleanQuery::default();
    for v in values {
        q.should.push(build(field, Op::Term, v, false)?);
    }
    // ALLOC: one box a bool of a field's exact values.
    Ok(constant(Clause::Boolean(Box::new(q))))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn substring(c: &Clause) -> &SubstringQuery {
        let Clause::ConstantScore(inner) = c else {
            panic!("constant score: {c:?}");
        };
        let Clause::Extended(e) = &*inner.inner else {
            panic!("extended: {inner:?}");
        };
        let ExtendedQuery::Substring(q) = e.as_ref() else {
            panic!("substring: {e:?}");
        };
        q
    }

    #[test]
    fn each_operation_lowers_to_its_substring_kind() {
        let q = build("f", Op::Term, "a*b", false).expect("term");
        assert_eq!(substring(&q).kind(), SubstringKind::Exact);
        assert_eq!(substring(&q).pattern(), "a*b");
        let q = build("f", Op::Prefix, "a?b", false).expect("prefix");
        assert_eq!(substring(&q).kind(), SubstringKind::Wildcard);
        assert_eq!(substring(&q).pattern(), "a?b*", "the value is not escaped");
        let q = build("f", Op::Wildcard, "*x*", true).expect("wildcard");
        assert!(substring(&q).matcher().matches(b"aXb", &mut Vec::new()));
        let q = build("f", Op::Regexp, "a.+b", false).expect("regexp");
        assert_eq!(substring(&q).kind(), SubstringKind::Regexp);
    }

    #[test]
    fn a_pattern_that_matches_everything_is_an_exists_query() {
        for (op, value) in [
            (Op::Wildcard, "*"),
            (Op::Wildcard, "***"),
            (Op::Prefix, ""),
            (Op::Regexp, ".*"),
        ] {
            let q = build("f", op, value, false).expect("builds");
            let Clause::ConstantScore(inner) = &q else {
                panic!("constant score: {q:?}");
            };
            assert!(matches!(&*inner.inner, Clause::Exists(_)), "{op:?} {value}");
        }
        let q = build("f", Op::Term, "*", false).expect("term");
        assert_eq!(substring(&q).kind(), SubstringKind::Exact);
    }

    #[test]
    fn an_empty_term_or_wildcard_pattern_matches_nothing_but_an_empty_regexp_and_prefix_do_not() {
        for op in [Op::Term, Op::Wildcard] {
            assert_eq!(build("f", op, "", false).expect("builds"), match_none());
        }
        for op in [Op::Prefix, Op::Regexp] {
            assert_ne!(build("f", op, "", false).expect("builds"), match_none());
        }
        assert_ne!(
            build("f", Op::Term, "x", false).expect("builds"),
            match_none()
        );
    }

    #[test]
    fn a_malformed_regexp_is_a_400_and_too_many_terms_are_refused() {
        let e = build("f", Op::Regexp, "(open", false).expect_err("refused");
        assert_eq!(e.kind, "illegal_argument_exception");
        let many = vec!["x"; MAX_CLAUSES + 1];
        let e = terms("f", many.into_iter()).expect_err("too many");
        assert_eq!(e.kind, "too_many_clauses");
        assert!(terms("f", ["a", "b"].into_iter()).is_ok());
    }
}
