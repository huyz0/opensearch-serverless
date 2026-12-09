//! The `highlight_query` of each planned field, built as the engine's query:
//! `HighlightPhase` takes a field's matches from it in place of the search's
//! query, rewritten as the search's is.

use lucene_search::{Clause, join::has_late_joins};

use crate::fetch::highlight::Plan;
use crate::lucene_query::{QueryContext, shard_failure, to_lucene};
use crate::mapping::Mapping;
use crate::search::ShardError;

/// Builds each field's `highlight_query` into `plan`.
///
/// # Errors
/// A query that cannot be built (as a search's fails), a join, which needs the
/// shard's segments to resolve, or a query the highlighters cannot mark.
pub(crate) fn attach(
    plan: &mut Plan,
    cx: &QueryContext<'_>,
    mapping: &Mapping,
    (index, uuid): (&str, &str),
) -> Result<(), ShardError> {
    // A query a field inherits from the highlight is built once and shared.
    // ALLOC: one entry a distinct query, bounded by the body's recording.
    let mut done: Vec<(&crate::dsl::Query, Clause)> = Vec::new();
    for field in &mut plan.fields {
        let Some(query) = &field.options.query else {
            continue;
        };
        if let Some((_, built)) = done.iter().find(|(q, _)| *q == query) {
            // ALLOC: one copy of the built query a field that inherits it.
            field.query = Some(built.clone());
            continue;
        }
        let built = to_lucene(query, cx)
            .map_err(|f| ShardError::of_query(shard_failure(f, index, uuid)))?;
        let built = crate::dsl::queries::nested_build::skip_nested(built, mapping);
        let refused = |what: &str| {
            ShardError {
                status: 400,
                failure: crate::failure::Failure::plain(
                    "illegal_argument_exception",
                    // ALLOC: error path; one message.
                    format!("highlighting with {what} is not supported by this node yet"),
                ),
            }
        };
        if has_late_joins(&built) {
            return Err(refused("a [highlight_query] holding a join"));
        }
        if let Some(what) = crate::search_query_fields::unhighlightable(&built) {
            // ALLOC: error path; one message.
            return Err(refused(&format!("a [highlight_query] of {what} query")));
        }
        let clause = Clause::Boolean(Box::new(built));
        // ALLOC: one copy of the built query, as above.
        done.push((query, clause.clone()));
        field.query = Some(clause);
    }
    Ok(())
}
