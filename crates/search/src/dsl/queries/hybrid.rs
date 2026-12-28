//! The neural-search plugin's `hybrid` query: up to five sub-queries whose
//! scores are fused by a search pipeline's normalization-processor.
//!
//! Ported from `HybridQueryBuilder.fromXContent` at 3.10.0 with its messages
//! (fixtures/compat/hybrid). Served: `queries`, `filter` and
//! `pagination_depth`, as the search's own top-level query. Beside it the
//! search takes `from` and `size`; what it cannot take is refused when it
//! runs ([`crate::hybrid::refusal`]).

use crate::dsl::error::DslError;
use crate::dsl::queries::More;
use crate::dsl::query::{Query, parse_inner};
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{float_value, int_value};
use crate::fusion::MAX_SUB_QUERIES;

/// A parsed `hybrid` query.
#[derive(Clone, Debug, PartialEq)]
pub struct Hybrid {
    /// The sub-queries, one to five.
    pub queries: Vec<Query>,
    /// Narrows every sub-query.
    pub filter: Option<Query>,
    /// How many hits each shard keeps a sub-query; the search's `size` when
    /// unset.
    pub pagination_depth: Option<usize>,
}

/// `HybridQueryBuilder.fromXContent`; `top` is whether it is the search's own
/// query.
pub fn parse(p: &mut Parser<'_>, top: bool) -> Result<More, DslError> {
    if !top {
        return Err(DslError::illegal(
            "the [hybrid] query is only supported as the top-level query of a search",
        ));
    }
    // ALLOC: one entry a sub-query, at most MAX_SUB_QUERIES.
    let mut queries = Vec::new();
    let mut found = false;
    let mut filter = None;
    let mut depth = None;
    let mut current = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => current = p.text(),
            Some(Kind::StartObject) if current == "queries" => {
                found = true;
                push(p, &mut queries)?;
            }
            Some(Kind::StartArray) if current == "queries" => {
                found = true;
                loop {
                    push(p, &mut queries)?;
                    if matches!(p.next_token(), Some(Kind::EndArray) | None) {
                        break;
                    }
                }
            }
            Some(Kind::StartObject) if current == "filter" => filter = Some(parse_inner(p)?),
            Some(Kind::StartObject | Kind::StartArray) => return Err(unsupported_field(p)),
            Some(_) => match current {
                "pagination_depth" => {
                    let value = int_value(p)?;
                    depth = Some(usize::try_from(value).map_err(|_| {
                        DslError::parsing(
                            p.location(),
                            "[hybrid] query [pagination_depth] must not be negative",
                        )
                    })?);
                }
                "boost" if (float_value(p)? - 1.0).abs() < f32::EPSILON => {}
                "boost" => return Err(DslError::unsupported("a [hybrid] boost other than 1")),
                "_name" => crate::dsl::values::name_value(p)?,
                _ => return Err(unsupported_field(p)),
            },
        }
    }
    if !found {
        return Err(DslError::parsing(
            p.location(),
            "[hybrid] requires 'queries' field with at least one clause",
        ));
    }
    // ALLOC: one entry a sub-query, at most MAX_SUB_QUERIES.
    Ok(More::Hybrid(Box::new(Hybrid {
        queries,
        filter,
        pagination_depth: depth,
    })))
}

fn unsupported_field(p: &Parser<'_>) -> DslError {
    DslError::parsing(p.location(), "Field is not supported by [hybrid] query")
}

fn push(p: &mut Parser<'_>, queries: &mut Vec<Query>) -> Result<(), DslError> {
    if queries.len() >= MAX_SUB_QUERIES {
        return Err(DslError::parsing(
            p.location(),
            "Number of sub-queries exceeds maximum supported by [hybrid] query",
        ));
    }
    queries.push(parse_inner(p)?);
    Ok(())
}
