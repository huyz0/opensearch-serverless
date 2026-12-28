//! The range a search's query requires of a field, for the memory a
//! histogram's buckets reserve: every document the aggregations see matches
//! the query, so a `range` on the field among its required clauses (the
//! query itself, or a `bool`'s `must` and `filter`) bounds the field's values
//! the histogram buckets. The bounds are read as the query reads them
//! (`RangeQueryBuilder.doToQuery`), date math at the request's instant.

use crate::dsl::Query;
use crate::mapping::FieldType;

/// The query whose required ranges bound the fields' values, and the
/// instant its date math is read at.
#[derive(Clone, Copy)]
pub struct QueryRanges<'a> {
    query: Option<&'a Query>,
    now: Option<i64>,
}

impl<'a> QueryRanges<'a> {
    /// No query: nothing bounds a field. A `global` aggregation sees every
    /// document, whatever the query.
    pub const NONE: QueryRanges<'static> = QueryRanges {
        query: None,
        now: None,
    };

    /// The required ranges of `query`, its date math read at `now`.
    pub fn of(query: Option<&'a Query>, now: Option<i64>) -> Self {
        Self { query, now }
    }

    /// The least and greatest value of the field `field`, of type `ty`, a
    /// matching document can hold: `None` when the query requires no range
    /// of it, or one this cannot read. An empty range has its least above
    /// its greatest.
    pub fn of_field(&self, field: &str, ty: &FieldType) -> Option<(i64, i64)> {
        required(self.query?, field, ty, self.now)
    }
}

fn required(query: &Query, field: &str, ty: &FieldType, now: Option<i64>) -> Option<(i64, i64)> {
    match query {
        Query::Range {
            field: f,
            from,
            to,
            include_lower,
            include_upper,
            date,
            ..
        } if f == field => match ty {
            FieldType::Date => {
                // Without the search's instant, `now` here and in the query
                // are read at different times: the bound is not used.
                let unanchored = |v: &Option<crate::dsl::Value>| {
                    now.is_none() && v.as_ref().is_some_and(|v| v.text().contains("now"))
                };
                if unanchored(from) || unanchored(to) {
                    return None;
                }
                let lower = match from {
                    Some(v) => {
                        crate::date_math::lower_bound_with(v.text(), *include_lower, now, *date)
                            .ok()?
                    }
                    None => i64::MIN,
                };
                let upper = match to {
                    Some(v) => {
                        crate::date_math::upper_bound_with(v.text(), *include_upper, now, *date)
                            .ok()?
                    }
                    None => i64::MAX,
                };
                Some((lower, upper))
            }
            FieldType::Int { .. } | FieldType::Long => {
                match crate::numbers::long_range(
                    from.as_ref(),
                    to.as_ref(),
                    *include_lower,
                    *include_upper,
                ) {
                    Ok(Some(bounds)) => Some(bounds),
                    // A range no value is in: nothing matches.
                    Ok(None) => Some((0, -1)),
                    Err(_) => None,
                }
            }
            _ => None,
        },
        Query::Bool(b) => b
            .must
            .iter()
            .chain(&b.filter)
            .filter_map(|q| required(q, field, ty, now))
            .reduce(|(a, b), (c, d)| (a.max(c), b.min(d))),
        Query::Named(n) => required(&n.query, field, ty, now),
        _ => None,
    }
}
