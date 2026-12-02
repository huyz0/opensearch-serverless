//! The span queries: `span_term`, `span_near` (with `span_gap`), `span_or`,
//! `span_not`, `span_first`, `span_containing`, `span_within`,
//! `span_field_masking` (also `field_masking_span`) and, through
//! [`span_multi`](super::span_multi), `span_multi`.
//!
//! Ported from the builders' `fromXContent` (server/src/main/java/org/
//! opensearch/index/query/Span*QueryBuilder.java and
//! FieldMaskingSpanQueryBuilder.java) at OpenSearch 3.10.0, with their
//! messages. [`spans_build`](super::spans_build) holds their `doToQuery`.

use super::More;
use crate::dsl::error::DslError;
use crate::dsl::query::{Query, does_not_support, multiple_fields, next_or_end, parse_inner};
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{Value, float_value, int_value, name_value, object_value};

/// A parsed span query.
#[derive(Clone, Debug, PartialEq)]
pub enum Span {
    /// `span_term`: a field and its value.
    Term(String, Value),
    /// `span_near`.
    Near {
        /// The clauses, in order.
        clauses: Vec<Span>,
        /// `slop`.
        slop: i32,
        /// `in_order`.
        in_order: bool,
    },
    /// `span_or`.
    Or(Vec<Span>),
    /// `span_not`.
    Not {
        /// `include`.
        include: Box<Span>,
        /// `exclude`.
        exclude: Box<Span>,
        /// `pre`, or `dist`; never negative.
        pre: i32,
        /// `post`, or `dist`; never negative.
        post: i32,
    },
    /// `span_first`: the match and its `end`.
    First(Box<Span>, i32),
    /// `span_containing`: big and little.
    Containing(Box<Span>, Box<Span>),
    /// `span_within`: big and little.
    Within(Box<Span>, Box<Span>),
    /// `span_field_masking`: the query and the field it reports.
    Masking(Box<Span>, String),
    /// `span_gap`: a field and a width, only within a `span_near`.
    Gap(String, i32),
    /// `span_multi`: its multi-term query.
    Multi(Box<Query>),
}

/// Parses span query `name`: the parser is on the query object's start,
/// and ends on its end.
pub fn parse(name: &str, p: &mut Parser<'_>) -> Result<More, DslError> {
    let (span, boost) = match name {
        "span_term" => term(p)?,
        "span_near" => near(p)?,
        "span_or" => or(p)?,
        "span_not" => not(p)?,
        "span_first" => first(p)?,
        "span_containing" => big_little(p, "span_containing")?,
        "span_within" => big_little(p, "span_within")?,
        "span_gap" => (gap(p)?, 1.0),
        "span_multi" => super::span_multi::parse(p)?,
        _ => masking(p)?,
    };
    // ALLOC: one box a span query, bounded by the body's recording.
    Ok(More::Span(Box::new(span), boost))
}

/// `parseInnerQueryBuilder`, which must give a span query of default
/// boost (`checkNoBoost`).
fn clause(p: &mut Parser<'_>, query: &str, field: &str, not_span: &str) -> Result<Span, DslError> {
    let parsed = parse_inner(p)?;
    match parsed {
        Query::More(m) => match *m {
            More::Span(s, boost) => {
                if boost != 1.0 {
                    // ALLOC: error path; one message.
                    let mut shown = Vec::new();
                    // `Float.toString` of the boost; an in-memory write.
                    let _ = crate::response::write_java_float(&mut shown, boost);
                    return Err(DslError::parsing(
                        p.location(),
                        // ALLOC: error path; one message.
                        format!(
                            "{query} [{field}] as a nested span clause can't have non-default boost value [{}]",
                            String::from_utf8_lossy(&shown)
                        ),
                    ));
                }
                Ok(*s)
            }
            // ALLOC: error path; one message.
            _ => Err(DslError::parsing(p.location(), not_span.to_owned())),
        },
        Query::Named(n) if matches!(&n.query, Query::More(m) if matches!(**m, More::Span(..))) => {
            Err(DslError::unsupported(
                "a [_name] on a clause inside a span query",
            ))
        }
        // ALLOC: error path; one message.
        _ => Err(DslError::parsing(p.location(), not_span.to_owned())),
    }
}

/// `SpanTermQueryBuilder.fromXContent`.
fn term(p: &mut Parser<'_>) -> Result<(Span, f32), DslError> {
    const Q: &str = "span_term";
    let mut field: Option<&str> = None;
    let mut value = None;
    let mut boost = 1.0;
    let mut current = "";
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => current = p.text(),
            Kind::StartObject => {
                if let Some(f) = field {
                    return Err(multiple_fields(p, Q, f, current));
                }
                field = Some(current);
                while let Some(token) = next_or_end(p, Kind::EndObject) {
                    match (token, current) {
                        (Kind::FieldName, _) => current = p.text(),
                        (_, "term" | "value") => value = object_value(p)?,
                        (_, "boost") => boost = float_value(p)?,
                        (_, "_name") => name_value(p)?,
                        _ => return Err(does_not_support(p, Q, current)),
                    }
                }
            }
            Kind::StartArray => {
                return Err(DslError::unsupported(
                    "a [span_term] value that is an array",
                ));
            }
            _ => {
                if let Some(f) = field {
                    return Err(multiple_fields(p, Q, f, p.current_name().unwrap_or("")));
                }
                field = Some(current);
                value = object_value(p)?;
            }
        }
    }
    let (Some(field), Some(value)) = (field.filter(|f| !f.is_empty()), value) else {
        return Err(DslError::illegal(if field.is_none_or(str::is_empty) {
            "field name is null or empty"
        } else {
            "value cannot be null"
        }));
    };
    // ALLOC: one field name a clause, bounded by the body's recording.
    Ok((Span::Term(field.to_owned(), value), boost))
}

/// The `boost` and `_name` every span query takes, from a value token.
fn common(p: &Parser<'_>, query: &str, current: &str, boost: &mut f32) -> Result<(), DslError> {
    match current {
        "boost" => *boost = float_value(p)?,
        "_name" => name_value(p)?,
        _ => return Err(does_not_support(p, query, current)),
    }
    Ok(())
}

/// The clauses of a `span_near` or `span_or`, from the array's start.
fn clauses(p: &mut Parser<'_>, query: &str, field: &str) -> Result<Vec<Span>, DslError> {
    // ALLOC: one message a span_near or span_or, used if a clause is not a span.
    let not_span = format!("{query} [clauses] must be of type span query");
    // ALLOC: one entry a clause, bounded by the body's recording.
    let mut out = Vec::new();
    while next_or_end(p, Kind::EndArray).is_some() {
        out.push(clause(p, query, field, &not_span)?);
    }
    Ok(out)
}

/// `SpanNearQueryBuilder.fromXContent`.
fn near(p: &mut Parser<'_>) -> Result<(Span, f32), DslError> {
    const Q: &str = "span_near";
    let mut boost = 1.0;
    let mut slop = 0;
    let mut in_order = true;
    // ALLOC: none until a clause is read.
    let mut found = Vec::new();
    let mut current = "";
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => current = p.text(),
            Kind::StartArray if current == "clauses" => found.extend(clauses(p, Q, current)?),
            Kind::StartArray | Kind::StartObject => return Err(does_not_support(p, Q, current)),
            _ => match current {
                "in_order" => in_order = crate::dsl::values::bool_value(p)?,
                "slop" => slop = int_value(p)?,
                _ => common(p, Q, current, &mut boost)?,
            },
        }
    }
    if found.is_empty() {
        return Err(DslError::parsing(
            p.location(),
            "span_near must include [clauses]",
        ));
    }
    let span = Span::Near {
        clauses: found,
        slop,
        in_order,
    };
    Ok((span, boost))
}

/// `SpanOrQueryBuilder.fromXContent`.
fn or(p: &mut Parser<'_>) -> Result<(Span, f32), DslError> {
    const Q: &str = "span_or";
    let mut boost = 1.0;
    // ALLOC: none until a clause is read.
    let mut found = Vec::new();
    let mut current = "";
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => current = p.text(),
            Kind::StartArray if current == "clauses" => found.extend(clauses(p, Q, current)?),
            Kind::StartArray => return Err(does_not_support(p, Q, current)),
            _ => common(p, Q, current, &mut boost)?,
        }
    }
    if found.is_empty() {
        return Err(DslError::parsing(
            p.location(),
            "span_or must include [clauses]",
        ));
    }
    Ok((Span::Or(found), boost))
}

/// One named span clause of an object query.
fn object_clause(p: &mut Parser<'_>, query: &str, field: &str) -> Result<Box<Span>, DslError> {
    // ALLOC: one message a named clause, used if it is not a span.
    let not_span = format!("{query} [{field}] must be of type span query");
    // ALLOC: one box a clause, bounded by the body's recording.
    Ok(Box::new(clause(p, query, field, &not_span)?))
}

/// `SpanNotQueryBuilder.fromXContent`.
fn not(p: &mut Parser<'_>) -> Result<(Span, f32), DslError> {
    const Q: &str = "span_not";
    let mut boost = 1.0;
    let (mut include, mut exclude) = (None, None);
    let (mut dist, mut pre, mut post) = (None, None, None);
    let mut current = "";
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => current = p.text(),
            Kind::StartObject if current == "include" => {
                include = Some(object_clause(p, Q, current)?)
            }
            Kind::StartObject if current == "exclude" => {
                exclude = Some(object_clause(p, Q, current)?)
            }
            Kind::StartObject => return Err(does_not_support(p, Q, current)),
            _ => match current {
                "dist" => dist = Some(int_value(p)?),
                "pre" => pre = Some(int_value(p)?),
                "post" => post = Some(int_value(p)?),
                _ => common(p, Q, current, &mut boost)?,
            },
        }
    }
    let Some(include) = include else {
        return Err(DslError::parsing(
            p.location(),
            "span_not must have [include] span query clause",
        ));
    };
    let Some(exclude) = exclude else {
        return Err(DslError::parsing(
            p.location(),
            "span_not must have [exclude] span query clause",
        ));
    };
    if dist.is_some() && (pre.is_some() || post.is_some()) {
        return Err(DslError::parsing(
            p.location(),
            "span_not can either use [dist] or [pre] & [post] (or none)",
        ));
    }
    // `dist(d)` sets both; each is floored at 0.
    let floor = |v: Option<i32>| v.or(dist).map_or(0, |v: i32| v.max(0));
    let span = Span::Not {
        include,
        exclude,
        pre: floor(pre),
        post: floor(post),
    };
    Ok((span, boost))
}

/// `SpanFirstQueryBuilder.fromXContent`.
fn first(p: &mut Parser<'_>) -> Result<(Span, f32), DslError> {
    const Q: &str = "span_first";
    let mut boost = 1.0;
    let (mut matched, mut end) = (None, None);
    let mut current = "";
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => current = p.text(),
            Kind::StartObject if current == "match" => {
                matched = Some(object_clause(p, Q, current)?)
            }
            Kind::StartObject => return Err(does_not_support(p, Q, current)),
            _ => match current {
                "end" => end = Some(int_value(p)?),
                _ => common(p, Q, current, &mut boost)?,
            },
        }
    }
    let Some(matched) = matched else {
        return Err(DslError::parsing(
            p.location(),
            "span_first must have [match] span query clause",
        ));
    };
    let Some(end) = end else {
        return Err(DslError::parsing(
            p.location(),
            "span_first must have [end] set for it",
        ));
    };
    if end < 0 {
        return Err(DslError::illegal("parameter [end] needs to be positive."));
    }
    Ok((Span::First(matched, end), boost))
}

/// `SpanContainingQueryBuilder` and `SpanWithinQueryBuilder.fromXContent`.
fn big_little(p: &mut Parser<'_>, q: &str) -> Result<(Span, f32), DslError> {
    let mut boost = 1.0;
    let (mut big, mut little) = (None, None);
    let mut current = "";
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => current = p.text(),
            Kind::StartObject if current == "big" => big = Some(object_clause(p, q, current)?),
            Kind::StartObject if current == "little" => {
                little = Some(object_clause(p, q, current)?)
            }
            Kind::StartObject => return Err(does_not_support(p, q, current)),
            _ => common(p, q, current, &mut boost)?,
        }
    }
    // `span_within` checks its clauses while parsing; `span_containing`
    // leaves them to its constructor.
    let missing = |name: &str| {
        if q == "span_within" {
            // ALLOC: error path; one message.
            DslError::parsing(p.location(), format!("span_within must include [{name}]"))
        } else {
            // ALLOC: error path; one message.
            DslError::illegal(format!("inner clause [{name}] cannot be null."))
        }
    };
    let Some(big) = big else {
        return Err(missing("big"));
    };
    let Some(little) = little else {
        return Err(missing("little"));
    };
    let span = if q == "span_containing" {
        Span::Containing(big, little)
    } else {
        Span::Within(big, little)
    };
    Ok((span, boost))
}

/// `FieldMaskingSpanQueryBuilder.fromXContent`.
fn masking(p: &mut Parser<'_>) -> Result<(Span, f32), DslError> {
    const Q: &str = "span_field_masking";
    let mut boost = 1.0;
    let (mut inner, mut field) = (None, None);
    let mut current = "";
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => current = p.text(),
            Kind::StartObject if current == "query" => {
                // ALLOC: one box a masked clause, bounded by the body's recording.
                inner = Some(Box::new(clause(
                    p,
                    Q,
                    current,
                    "[span_field_masking] query must be of type span query",
                )?));
            }
            Kind::StartObject => return Err(does_not_support(p, Q, current)),
            // ALLOC: one field name a query.
            _ if current == "field" => field = Some(p.text().to_owned()),
            _ => common(p, Q, current, &mut boost)?,
        }
    }
    let Some(inner) = inner else {
        return Err(DslError::parsing(
            p.location(),
            "span_field_masking must have [query] span query clause",
        ));
    };
    let Some(field) = field else {
        return Err(DslError::parsing(
            p.location(),
            "span_field_masking must have [field] set for it",
        ));
    };
    if field.is_empty() {
        return Err(DslError::illegal("field name is null or empty"));
    }
    Ok((Span::Masking(inner, field), boost))
}

/// `SpanGapQueryBuilder.fromXContent`: one field and its width.
fn gap(p: &mut Parser<'_>) -> Result<Span, DslError> {
    let mut field: Option<&str> = None;
    let mut width = 0;
    while let Some(token) = next_or_end(p, Kind::EndObject) {
        match token {
            Kind::FieldName => {
                let current = p.text();
                if let Some(f) = field {
                    return Err(multiple_fields(p, "span_gap", f, current));
                }
                field = Some(current);
            }
            k if k.is_value() => width = int_value(p)?,
            // Java's loop walks into a container: `[3]` is width 3, and a
            // field inside an object is a second field.
            _ => {}
        }
    }
    let Some(field) = field.filter(|f| !f.is_empty()) else {
        return Err(DslError::illegal("[span_gap] field name is null or empty"));
    };
    // ALLOC: one field name a gap.
    Ok(Span::Gap(field.to_owned(), width))
}

#[cfg(test)]
#[path = "spans_tests.rs"]
mod tests;
