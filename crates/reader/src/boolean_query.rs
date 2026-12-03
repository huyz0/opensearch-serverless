//! Queries on a `boolean` field: `BooleanFieldMapper.BooleanFieldType`'s
//! `indexedValueForSearch`, `termQuery`, `termsQuery` and `rangeQuery` at
//! OpenSearch 3.10.0. A value is indexed as the term `T` or `F`, and a
//! document's doc value is 1 or 0.

use lucene_search::query::FieldExistsQuery;
use lucene_search::{Clause, ConstantScoreQuery, TermQuery};

use crate::dsl::Value;
use crate::failure::Failure;
use crate::lucene_query::match_none;

/// `BooleanFieldMapper.Values.TRUE` and `FALSE`.
const TRUE: &[u8] = b"T";
const FALSE: &[u8] = b"F";

/// `indexedValueForSearch`: whether `value` is true, refusing other text.
pub(crate) fn parse(value: &Value) -> Result<bool, Failure> {
    match value {
        Value::Bool(b) => Ok(*b),
        other => match other.text() {
            "true" => Ok(true),
            "false" => Ok(false),
            text => Err(Failure::plain(
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!("Can't parse boolean value [{text}], expected [true] or [false]"),
            )),
        },
    }
}

/// `termQuery`: the term of `value`, scored as a term query is.
pub(crate) fn term(field: &str, value: &Value) -> Result<Clause, Failure> {
    Ok(of(field, parse(value)?))
}

fn of(field: &str, value: bool) -> Clause {
    let bytes = if value { TRUE } else { FALSE };
    // ALLOC: the field name and one byte, once a term query.
    Clause::Term(TermQuery::new(field, bytes.to_vec()))
}

/// `existsQuery` of a field with doc values: every document with a value.
fn exists(field: &str) -> Clause {
    // ALLOC: one box an exists query.
    Clause::ConstantScore(Box::new(ConstantScoreQuery::new(
        Clause::Exists(FieldExistsQuery::new(field)),
        1.0,
    )))
}

/// `termsQuery`: one term, both (every document with a value), or none.
pub(crate) fn terms(field: &str, values: &[Value]) -> Result<Clause, Failure> {
    let (mut t, mut f) = (false, false);
    for value in values {
        if parse(value)? {
            t = true;
        } else {
            f = true;
        }
        if t && f {
            return Ok(exists(field));
        }
    }
    Ok(match (t, f) {
        (true, _) => of(field, true),
        (_, true) => of(field, false),
        _ => match_none(),
    })
}

/// `rangeQuery`: an open end is `false` below and `true` above, both included.
pub(crate) fn range(
    field: &str,
    from: Option<&Value>,
    to: Option<&Value>,
    include_lower: bool,
    include_upper: bool,
) -> Result<Clause, Failure> {
    let (lower, include_lower) = match from {
        Some(v) => (parse(v)?, include_lower),
        None => (false, true),
    };
    let (upper, include_upper) = match to {
        Some(v) => (parse(v)?, include_upper),
        None => (true, true),
    };
    Ok(match (lower, upper) {
        _ if lower == upper && include_lower && include_upper => of(field, lower),
        _ if lower == upper => match_none(),
        (true, _) => match_none(),
        _ => match (include_lower, include_upper) {
            (false, false) => match_none(),
            (false, true) => of(field, true),
            (true, false) => of(field, false),
            (true, true) => exists(field),
        },
    })
}

#[cfg(test)]
#[path = "boolean_query_tests.rs"]
mod tests;
