//! `regexp` queries: the `flags` and `flags_value` Lucene `RegExp` syntax flags a pattern is read under, and the clause built.

use lucene_search::{Clause, RegexpQuery};

use crate::dsl::error::DslError;
use crate::dsl::queries::build::{MAX_REGEX_LENGTH, string_query};
use crate::dsl::queries::wildcard_field;
use crate::failure::Failure;
use crate::lucene_query::QueryContext;

/// `RegexpFlag.resolveValue`: `|`-separated names; `ALL` wins at once, `NONE`
/// adds nothing, an unknown name is refused.
pub(super) fn named(named: Option<&str>) -> Result<u32, DslError> {
    use lucene_codecs::regexp::{ALL, ANYSTRING, EMPTY, INTERSECTION, INTERVAL};
    let Some(named) = named.filter(|n| !n.is_empty()) else {
        return Ok(ALL);
    };
    let mut flags = 0;
    for name in named.split('|').filter(|n| !n.is_empty()) {
        match name.to_uppercase().as_str() {
            "ALL" => return Ok(ALL),
            "NONE" => {}
            "INTERSECTION" => flags |= INTERSECTION,
            "EMPTY" => flags |= EMPTY,
            "ANYSTRING" => flags |= ANYSTRING,
            "INTERVAL" => flags |= INTERVAL,
            "COMPLEMENT" => return Err(DslError::unsupported("[regexp] [flags] COMPLEMENT")),
            _ => {
                return Err(DslError::illegal(
                    // ALLOC: error path; one message.
                    format!("Unknown regexp flag [{name}]"),
                ));
            }
        }
    }
    Ok(flags)
}

/// A `flags_value`: the default (`0xffff` as stock's `ALL`, or Lucene's own
/// `0xff`) or a union of the served flag bits; the complement bit and any
/// other bit are refused.
pub(super) fn value(value: i32) -> Result<u32, DslError> {
    use lucene_codecs::regexp::{ALL, ANYSTRING, AUTOMATON, EMPTY, INTERSECTION, INTERVAL};
    if value == 0xffff || value == 0xff {
        return Ok(ALL);
    }
    let served = INTERSECTION | EMPTY | ANYSTRING | AUTOMATON | INTERVAL;
    match u32::try_from(value) {
        Ok(bits) if bits & !served == 0 => Ok(bits),
        _ => Err(DslError::unsupported(
            "[regexp] [flags_value] with the complement flag or an unknown bit",
        )),
    }
}

/// `regexpQuery` on one field, refused past `index.max_regex_length`.
pub(crate) fn clause(
    cx: &QueryContext<'_>,
    field: &str,
    value: &str,
    flags: u32,
) -> Result<Clause, Failure> {
    if value.chars().count() > MAX_REGEX_LENGTH && cx.mapping.get(field).is_some() {
        return Err(Failure::plain(
            "illegal_argument_exception",
            // ALLOC: error path; one message.
            format!(
                "The length of regex [{}] used in the Regexp Query request has exceeded the \
                 allowed maximum of [{MAX_REGEX_LENGTH}]. This maximum can be set by \
                 changing the [index.max_regex_length] index level setting.",
                value.chars().count()
            ),
        ));
    }
    if let Some(f) = crate::lucene_normalized::of(cx, field) {
        let value = crate::lucene_normalized::normalise(cx, field, f, value)?;
        return Ok(Clause::Regexp(
            RegexpQuery::new(field, &value).with_flags(flags),
        ));
    }
    if wildcard_field::is_wildcard(cx, field)? {
        let value = wildcard_field::normalised(cx, field, value)?;
        return wildcard_field::build_regexp(field, &value, flags);
    }
    string_query(cx, "regexp", field, || {
        Clause::Regexp(RegexpQuery::new(field, value).with_flags(flags))
    })
}
