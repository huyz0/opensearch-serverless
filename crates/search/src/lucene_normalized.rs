//! A `keyword` field with a normalizer: a queried value is normalised the way
//! the field's values were when indexed (`KeywordFieldType.termQuery`).

use lucene_search::{Clause, ConstantScoreQuery, TermInSetQuery, TermQuery};

use crate::dsl::Value;
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, unsupported};
use crate::mapping::Field;

/// The field `field` names when it has a normalizer.
pub(crate) fn of<'m>(cx: &QueryContext<'m>, field: &str) -> Option<&'m Field> {
    cx.mapping.get(field).filter(|f| f.normalizer.is_some())
}

/// `text` as the field's normalizer writes a value
/// (`KeywordFieldType.indexedValueForSearch`).
pub(crate) fn normalise(
    cx: &QueryContext<'_>,
    field: &str,
    f: &Field,
    text: &str,
) -> Result<String, Failure> {
    if !f.indexed {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "searching the field [{field}], which is not indexed,"
        )));
    }
    // The built-in `lowercase` normalizer needs no definition.
    if f.normalizer.as_deref() == Some("lowercase") {
        return Ok(oss_doc::lowercase::simple(text));
    }
    let normalizer = f
        .normalizer
        .as_deref()
        .and_then(|n| cx.custom.and_then(|c| c.normalizer(n)))
        .ok_or_else(|| {
            // ALLOC: error path; one message.
            Failure::plain(
                "illegal_argument_exception",
                format!("the normalizer of field [{field}] is not available"),
            )
        })?;
    oss_doc::lucene::custom::normalize(normalizer, text)
        // ALLOC: error path; one message.
        .map_err(|e| Failure::plain("illegal_argument_exception", e.message().to_owned()))
}

/// A `wildcard` pattern with each literal run between `*` and `?` normalised
/// (`StringFieldType.normalizeWildcardPattern`). A pattern with an escape is
/// refused: where an escaped character ends a run is not modelled.
pub(crate) fn wildcard_pattern(
    cx: &QueryContext<'_>,
    field: &str,
    f: &Field,
    pattern: &str,
) -> Result<String, Failure> {
    if pattern.contains('\\') {
        // ALLOC: error path; one message.
        return Err(unsupported(&format!(
            "an escape in a wildcard pattern on the normalised field [{field}]"
        )));
    }
    // ALLOC: the pattern, once a wildcard query.
    let mut out = String::with_capacity(pattern.len());
    let mut run = String::new();
    for c in pattern.chars() {
        if matches!(c, '*' | '?') {
            if !run.is_empty() {
                out.push_str(&normalise(cx, field, f, &run)?);
                run.clear();
            }
            out.push(c);
        } else {
            run.push(c);
        }
    }
    if !run.is_empty() {
        out.push_str(&normalise(cx, field, f, &run)?);
    }
    Ok(out)
}

/// The terms a keyword field with a normalizer is searched by: each value
/// normalised the way the field's values were when indexed.
pub(crate) fn terms_of<'v>(
    cx: &QueryContext<'_>,
    field: &str,
    f: &crate::mapping::Field,
    values: impl Iterator<Item = &'v Value>,
) -> Result<Vec<Vec<u8>>, Failure> {
    // ALLOC: one term a value, at most MAX_TERMS_COUNT.
    values
        .map(|v| normalise(cx, field, f, v.text()).map(String::into_bytes))
        .collect()
}

/// `KeywordFieldType.termQuery` of a field with a normalizer.
pub(crate) fn term(
    cx: &QueryContext<'_>,
    field: &str,
    f: &crate::mapping::Field,
    value: &Value,
) -> Result<Clause, Failure> {
    let mut terms = terms_of(cx, field, f, std::iter::once(value))?;
    let term = terms.pop().unwrap_or_default();
    // ALLOC: the field name and the term's bytes, once a term query.
    let query = TermQuery::new(field, term);
    // ALLOC: one box a keyword term query.
    Ok(Clause::ConstantScore(Box::new(ConstantScoreQuery::new(
        query, 1.0,
    ))))
}

/// The `terms` query of such a field: the values normalised, as one set.
pub(crate) fn terms(
    cx: &QueryContext<'_>,
    field: &str,
    f: &Field,
    values: &[Value],
) -> Result<Clause, Failure> {
    use crate::dsl::queries::build::MAX_TERMS_COUNT;
    if values.is_empty() {
        return Ok(crate::lucene_query::match_none());
    }
    if values.len() > MAX_TERMS_COUNT {
        return Err(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "The number of terms [{}] used in the Terms Query request has exceeded the \
                 allowed maximum of [{MAX_TERMS_COUNT}]. This maximum can be set by changing \
                 the [index.max_terms_count] index level setting.",
                values.len()
            ),
        ));
    }
    let terms = terms_of(cx, field, f, values.iter())?;
    Ok(Clause::TermInSet(TermInSetQuery::new(field, terms)))
}
