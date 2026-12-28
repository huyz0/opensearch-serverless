//! `parent_id`: the children of one type of the parent with a given id.
//!
//! Ported from `ParentIdQueryBuilder`'s parser and `doToQuery`
//! (modules/parent-join/src/main/java/org/opensearch/join/query/ParentIdQueryBuilder.java)
//! at OpenSearch 3.10.0: a term query on the child's parent-id field
//! (`<join field>#<parent>`, which the writer indexes with the parent's id),
//! with the child's relation name as a filter on the join field.

use lucene_search::{BooleanQuery, Clause, TermQuery};

use super::More;
use super::geo_distance::shard_failure;
use crate::dsl::error::DslError;
use crate::dsl::tokens::{Kind, Parser};
use crate::dsl::values::{bool_value, float_value, name_value};
use crate::failure::Failure;
use crate::lucene_query::{QueryContext, match_none, unsupported};

/// A parsed `parent_id` query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentId {
    /// `type`: the child relation.
    pub ty: Option<String>,
    /// `id`: the parent's `_id`.
    pub id: Option<String>,
    /// `ignore_unmapped`: an index without the join field or the relation
    /// matches nothing rather than failing.
    pub ignore_unmapped: bool,
}

/// `[parent_id] query does not support [<key>]`.
fn not_supported(p: &Parser<'_>, key: &str) -> DslError {
    // ALLOC: error path; one message.
    DslError::parsing(
        p.location(),
        format!("[parent_id] query does not support [{key}]"),
    )
}

/// `fromXContent`: on the query object's start, ends on its end.
pub fn parse(p: &mut Parser<'_>) -> Result<More, DslError> {
    let mut q = ParentId {
        ty: None,
        id: None,
        ignore_unmapped: false,
    };
    let mut boost = 1.0;
    let mut key = "";
    loop {
        match p.next_token() {
            Some(Kind::EndObject) | None => break,
            Some(Kind::FieldName) => key = p.text(),
            Some(Kind::String | Kind::Number | Kind::Bool) => match key {
                // ALLOC: one string a query.
                "type" => q.ty = Some(p.text().to_owned()),
                // ALLOC: one string a query.
                "id" => q.id = Some(p.text().to_owned()),
                "ignore_unmapped" => q.ignore_unmapped = bool_value(p)?,
                "boost" => boost = float_value(p)?,
                "_name" => name_value(p)?,
                _ => return Err(not_supported(p, key)),
            },
            Some(_) => return Err(not_supported(p, key)),
        }
    }
    // ALLOC: one box a parent_id query.
    Ok(More::ParentId(Box::new(q), boost))
}

/// `doToQuery`: the term on the child's parent-id field, filtered to the
/// child's relation.
pub fn build(cx: &QueryContext<'_>, q: &ParentId) -> Result<Clause, Failure> {
    let Some(join) = cx.mapping.join() else {
        if q.ignore_unmapped {
            return Ok(match_none());
        }
        let index = cx.shard.map_or("", |s| s.index);
        // ALLOC: error path; one message.
        return Err(shard_failure(format!(
            "[parent_id] no join field found for index [{index}]"
        )));
    };
    // `getChildren().contains(null)` is false: no `type` names no child.
    let found =
        q.ty.as_deref()
            .and_then(|ty| Some((ty, join.parent_of(ty)?)));
    let Some((ty, parent)) = found else {
        if q.ignore_unmapped {
            return Ok(match_none());
        }
        // ALLOC: error path; one message.
        return Err(shard_failure(format!(
            "[parent_id] no relation found for child [{}]",
            q.ty.as_deref().unwrap_or("null")
        )));
    };
    let Some(id) = q.id.as_deref() else {
        return Err(unsupported("a [parent_id] query without an [id]"));
    };
    // ALLOC: one boolean of two terms a query.
    let mut b = BooleanQuery::default();
    b.must.push(Clause::Term(TermQuery::new(
        join.parent_id_field(parent),
        id.as_bytes(),
    )));
    b.filter.push(Clause::Term(TermQuery::new(
        join.field.as_str(),
        ty.as_bytes(),
    )));
    // ALLOC: as above.
    Ok(Clause::Boolean(Box::new(b)))
}

#[cfg(test)]
#[path = "parent_id_tests.rs"]
mod tests;
