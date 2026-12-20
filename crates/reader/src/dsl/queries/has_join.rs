//! `has_child` and `has_parent`: parents by their children's matches, and
//! children by their parent's.
//!
//! Ported from `HasChildQueryBuilder` and `HasParentQueryBuilder`
//! (modules/parent-join/src/main/java/org/opensearch/join/query/) at
//! OpenSearch 3.10.0: the parsers, the checks of `minMaxChildren`, and
//! `doToQuery`'s `LateParsingQuery`, the engine's [`LateJoinQuery`]: a join
//! by global ordinal over the parent-id field `<join field>#<parent>`, which
//! the search resolves against its searcher before it runs.

use lucene_search::extended_query::ExtendedQuery;
use lucene_search::join::{LateJoinQuery, ScoreMode as JoinMode};
use lucene_search::{BooleanQuery, Clause, ConstantScoreQuery, TermQuery};

use super::More;
use super::geo_distance::shard_failure;
use super::nested::{ScoreMode, score_mode};
use super::single_field::does_not_support;
use crate::dsl::error::DslError;
use crate::dsl::query::{Query, parse_inner};
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, float_value, int_value, name_value};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, build, match_none};

/// A parsed `has_child` or `has_parent` query.
#[derive(Clone, Debug, PartialEq)]
pub struct HasJoin {
    /// Byte prefix of the shared parent ID for scoped queries.
    pub scope_prefix: Option<String>,
    /// True for `has_child`: parents are found by their children.
    pub child: bool,
    /// `type` (a child relation) or `parent_type`.
    pub ty: String,
    /// The query the other side's documents match.
    pub query: Query,
    /// `score_mode`, or `score: true` (`max`) for `has_parent`.
    pub score_mode: ScoreMode,
    /// `min_children` and `max_children`.
    pub min: i32,
    /// See `min`.
    pub max: i32,
    /// `ignore_unmapped`.
    pub ignore_unmapped: bool,
}

fn query_name(child: bool, scoped: bool) -> &'static str {
    match (child, scoped) {
        (true, true) => "scoped_has_child",
        (false, true) => "scoped_has_parent",
        (true, false) => "has_child",
        (false, false) => "has_parent",
    }
}

/// `fromXContent` of `has_child` (`child`) or `has_parent`: on the query
/// object's start, ends on its end. A `null` and an array's brackets are
/// passed over, as Java's loop passes over any token that is neither an
/// object nor a value, so an array's members read as the key's values.
pub fn parse(p: &mut Parser<'_>, child: bool, scoped: bool) -> Result<More, DslError> {
    let name = query_name(child, scoped);
    let mut scope_prefix = None;
    let type_key = if child { "type" } else { "parent_type" };
    let (mut ty, mut query, mut boost) = (None, None, 1.0);
    let (mut mode, mut min, mut max, mut ignore) = (ScoreMode::None, 1, i32::MAX, false);
    let mut key = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) if scoped && p.text() == "scope_prefix" => {
                if scope_prefix.is_some()
                    || !matches!(p.next_token(), Some(Kind::String))
                    || p.text().is_empty()
                {
                    return Err(DslError::illegal(
                        "scope_prefix requires one nonempty string",
                    ));
                }
                // ALLOC: one prefix bounded by the query body.
                scope_prefix = Some(p.text().to_owned());
                key = "";
            }
            Some(Kind::FieldName) => key = p.text(),
            Some(Kind::StartObject) if key == "query" => query = Some(parse_inner(p)?),
            Some(Kind::StartObject) if key == "inner_hits" => {
                // ALLOC: error path; one message.
                return Err(DslError::unsupported(&format!(
                    "[inner_hits] on a [{name}] query"
                )));
            }
            Some(Kind::StartObject) => return Err(does_not_support(p, name, key)),
            Some(Kind::String | Kind::Number | Kind::Bool) => match key {
                // ALLOC: one name a query.
                k if k == type_key => ty = Some(p.text().to_owned()),
                "score_mode" if child => mode = score_mode(p.text())?,
                "score" if !child => {
                    mode = if bool_value(p)? {
                        ScoreMode::Max
                    } else {
                        ScoreMode::None
                    };
                }
                "min_children" if child => min = int_value(p)?,
                "max_children" if child => max = int_value(p)?,
                "ignore_unmapped" => ignore = bool_value(p)?,
                "boost" => boost = float_value(p)?,
                "_name" => name_value(p)?,
                _ => return Err(does_not_support(p, name, key)),
            },
            Some(_) => {}
        }
    }
    let Some(ty) = ty else {
        // ALLOC: error path; one message.
        return Err(DslError::illegal(format!(
            "[{name}] requires '{type_key}' field"
        )));
    };
    let Some(query) = query else {
        // ALLOC: error path; one message.
        return Err(DslError::illegal(format!(
            "[{name}] requires 'query' field"
        )));
    };
    if min < 0 {
        // ALLOC: error path; one message.
        return Err(DslError::illegal(format!(
            "[{name}] requires non-negative 'min_children' field"
        )));
    }
    if max < 0 {
        // ALLOC: error path; one message.
        return Err(DslError::illegal(format!(
            "[{name}] requires non-negative 'max_children' field"
        )));
    }
    if max < min {
        // ALLOC: error path; one message.
        return Err(DslError::illegal(format!(
            "[{name}] 'max_children' is less than 'min_children'"
        )));
    }
    if scoped && scope_prefix.is_none() {
        return Err(DslError::illegal(
            "scope_prefix requires one nonempty string",
        ));
    }
    let q = HasJoin {
        scope_prefix,
        child,
        ty,
        query,
        score_mode: mode,
        min,
        max,
        ignore_unmapped: ignore,
    };
    // ALLOC: one box a join query.
    Ok(More::HasJoin(Box::new(q), boost))
}

/// A term of the join field.
fn relation(field: &str, name: &str) -> Clause {
    Clause::Term(TermQuery::new(field, name.as_bytes()))
}

/// `Queries.filtered(query, filter)`.
fn filtered(query: Clause, filter: Clause) -> Clause {
    // ALLOC: one boolean of two clauses a join query.
    Clause::Boolean(Box::new(BooleanQuery {
        must: vec![query],
        filter: vec![filter],
        ..BooleanQuery::default()
    }))
}

/// `doToQuery`: the join of the inner query's documents of one side to the
/// other side's, by the parent-id field.
pub fn build_join(cx: &QueryContext<'_>, q: &HasJoin) -> Result<Clause, Failure> {
    let name = query_name(q.child, q.scope_prefix.is_some());
    let Some(join) = cx.mapping.join() else {
        if q.ignore_unmapped {
            return Ok(match_none());
        }
        // ALLOC: error path; one message.
        return Err(shard_failure(format!(
            "[{name}] no join field has been configured"
        )));
    };
    let found = if q.child {
        join.parent_of(&q.ty)
    } else {
        join.relations
            .iter()
            .find(|(p, _)| *p == q.ty)
            .map(|(p, _)| p.as_str())
    };
    let Some(parent) = found else {
        if q.ignore_unmapped {
            return Ok(match_none());
        }
        let role = if q.child { "child" } else { "parent" };
        // ALLOC: error path; one message.
        return Err(shard_failure(format!(
            "[{name}] join field [{}] doesn't hold [{}] as a {role}",
            join.field, q.ty
        )));
    };
    let inner = build(&q.query, cx)?;
    let field = join.field.as_str();
    let (from, to) = if q.child {
        (
            filtered(inner, relation(field, &q.ty)),
            relation(field, parent),
        )
    } else {
        let children = join
            .relations
            .iter()
            .find(|(p, _)| p == parent)
            .map(|(_, c)| c.as_slice())
            .unwrap_or_default();
        // `getChildrenFilter`: any child relation of the parent, constant-scored.
        let any = BooleanQuery {
            // ALLOC: one clause a child relation, bounded by the mapping.
            should: children.iter().map(|c| relation(field, c)).collect(),
            ..BooleanQuery::default()
        };
        (
            filtered(inner, relation(field, parent)),
            // ALLOC: one box a join query.
            Clause::ConstantScore(Box::new(ConstantScoreQuery::new(
                Clause::Boolean(Box::new(any)),
                1.0,
            ))),
        )
    };
    let score_mode = match q.score_mode {
        ScoreMode::None => JoinMode::None,
        ScoreMode::Avg => JoinMode::Avg,
        ScoreMode::Max => JoinMode::Max,
        ScoreMode::Sum => JoinMode::Total,
        ScoreMode::Min => JoinMode::Min,
    };
    let late = LateJoinQuery {
        // ALLOC: one copy of the parsed prefix.
        scope_prefix: q.scope_prefix.as_ref().map(|s| s.as_bytes().to_vec()),
        // ALLOC: one field name and two boxes a join query.
        join_field: join.parent_id_field(parent),
        // ALLOC: as `join_field`.
        from_query: Box::new(from),
        // ALLOC: as `join_field`.
        to_query: Box::new(to),
        score_mode,
        min: q.min,
        max: q.max,
    };
    // ALLOC: one box a join query.
    Ok(Clause::Extended(Box::new(ExtendedQuery::LateJoin(late))))
}

#[cfg(test)]
#[path = "has_join_tests.rs"]
mod tests;
