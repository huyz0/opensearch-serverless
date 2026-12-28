//! `prefixQuery`, `wildcardQuery` and `regexpQuery` on string fields.

use lucene_search::{Clause, PrefixQuery, WildcardQuery};

use super::build::type_name;
use super::wildcard_field;
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, field_type, match_none};
use crate::mapping::FieldType;

/// `prefixQuery` on one field, as `newPrefixQuery` builds it per field.
pub(crate) fn prefix_clause(
    cx: &QueryContext<'_>,
    field: &str,
    term: &str,
) -> Result<Clause, Failure> {
    if let Some(f) = crate::lucene_normalized::of(cx, field) {
        let term = crate::lucene_normalized::normalise(cx, field, f, term)?;
        return Ok(Clause::Prefix(PrefixQuery::new(field, term.as_bytes())));
    }
    if wildcard_field::is_wildcard(cx, field)? {
        let term = wildcard_field::normalised(cx, field, term)?;
        return wildcard_field::build(field, wildcard_field::Op::Prefix, &term, false);
    }
    string_query(cx, "prefix", field, || {
        Clause::Prefix(PrefixQuery::new(field, term.as_bytes()))
    })
}

/// `wildcardQuery` on one field.
pub(crate) fn wildcard_clause(
    cx: &QueryContext<'_>,
    field: &str,
    pattern: &str,
) -> Result<Clause, Failure> {
    if let Some(f) = crate::lucene_normalized::of(cx, field) {
        let pattern = crate::lucene_normalized::wildcard_pattern(cx, field, f, pattern)?;
        return Ok(Clause::Wildcard(WildcardQuery::new(
            field,
            pattern.as_bytes(),
        )));
    }
    if wildcard_field::is_wildcard(cx, field)? {
        let pattern = wildcard_field::normalised(cx, field, pattern)?;
        return wildcard_field::build(field, wildcard_field::Op::Wildcard, &pattern, false);
    }
    string_query(cx, "wildcard", field, || {
        Clause::Wildcard(WildcardQuery::new(field, pattern.as_bytes()))
    })
}

/// `prefixQuery`, `wildcardQuery` and `regexpQuery`: string fields only;
/// any other type is a `QueryShardException`.
pub(crate) fn string_query(
    cx: &QueryContext<'_>,
    kind: &str,
    field: &str,
    make: impl FnOnce() -> Clause,
) -> Result<Clause, Failure> {
    let Some(ty) = field_type(cx, field)? else {
        return Ok(match_none());
    };
    match ty {
        FieldType::Text | FieldType::Keyword => Ok(make()),
        other => Err(Failure::opensearch(
            "query_shard_exception",
            // ALLOC: error path; one message.
            format!(
                "Can only use {kind} queries on keyword and text fields - not on [{field}] which \
                 is of type [{}]",
                type_name(other)
            ),
        )),
    }
}
