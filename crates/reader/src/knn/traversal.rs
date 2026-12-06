//! Validate inline queries without widening prepared top-k support.

use super::{Failure, Knn, Mode, Query, QueryContext, check, ignored, threshold};
use crate::dsl::queries::More;
use crate::mapping::Mapping;

pub(super) fn validate(query: &Query, cx: &QueryContext<'_>) -> Result<(), Failure> {
    walk(
        query,
        None,
        true,
        true,
        cx.mapping,
        &mut |knn, scope, prepared, reached| validate_node(knn, scope, prepared, reached, cx),
    )
}

/// Whether preparation or the query builder reaches a vector clause.
/// Explanation preflight checks the query shape before vector validation.
pub(crate) fn reaches_vector(query: &Query, mapping: &Mapping) -> bool {
    walk(
        query,
        None,
        true,
        true,
        mapping,
        &mut |knn, _, prepared, reached| {
            if executes(knn, prepared, reached) {
                Err(())
            } else {
                Ok(false)
            }
        },
    )
    .is_err()
}

// Prepared top-k nodes run even if an enclosing nested builder later skips
// its child. Radial nodes only run where the builder reaches them.
fn executes(knn: &Knn, prepared: bool, reached: bool) -> bool {
    reached || (prepared && matches!(knn.mode, Mode::TopK(_)))
}

fn validate_node(
    knn: &Knn,
    scope: Option<&str>,
    prepared: bool,
    reached: bool,
    cx: &QueryContext<'_>,
) -> Result<bool, Failure> {
    if !executes(knn, prepared, reached) {
        return Ok(false);
    }
    if matches!(knn.mode, Mode::TopK(_)) && !prepared {
        return Err(crate::lucene_query::unsupported("the [knn] query here"));
    }
    if ignored(knn, cx) {
        return Ok(false);
    }
    let field = check(knn, cx, scope)?;
    if !matches!(knn.mode, Mode::TopK(_)) {
        threshold(knn.mode, field.space)?;
    }
    Ok(true)
}

/// `prepared` mirrors the existing executor visitor; `reached` tracks the
/// query builder, which can skip nested and join children before building.
fn walk<E>(
    query: &Query,
    scope: Option<&str>,
    prepared: bool,
    reached: bool,
    mapping: &Mapping,
    inspect: &mut impl FnMut(&Knn, Option<&str>, bool, bool) -> Result<bool, E>,
) -> Result<(), E> {
    match query {
        Query::Named(n) => walk(&n.query, scope, prepared, reached, mapping, inspect)?,
        Query::Bool(b) => {
            for child in b
                .must
                .iter()
                .chain(&b.should)
                .chain(&b.must_not)
                .chain(&b.filter)
            {
                walk(child, scope, prepared, reached, mapping, inspect)?;
            }
        }
        Query::More(more) => match more.as_ref() {
            More::Knn(knn) => {
                if inspect(knn, scope, prepared, reached)?
                    && let Some(filter) = &knn.filter
                {
                    walk(filter, None, false, true, mapping, inspect)?;
                }
            }
            More::ConstantScore { filter, .. } => {
                walk(filter, scope, prepared, reached, mapping, inspect)?
            }
            More::DisMax { queries, .. } => {
                for query in queries {
                    walk(query, scope, prepared, reached, mapping, inspect)?;
                }
            }
            More::FunctionScore(fs, _) => {
                if let Some(query) = &fs.query {
                    walk(query, scope, prepared, reached, mapping, inspect)?;
                }
                for entry in &fs.functions {
                    if let Some(filter) = &entry.filter {
                        walk(filter, None, false, reached, mapping, inspect)?;
                    }
                }
            }
            More::Nested(n, _) => walk(
                &n.query,
                prepared.then_some(n.path.as_str()),
                prepared,
                reached && mapping.is_nested(&n.path),
                mapping,
                inspect,
            )?,
            More::Boosting {
                positive, negative, ..
            } => {
                walk(positive, None, false, reached, mapping, inspect)?;
                walk(negative, None, false, reached, mapping, inspect)?;
            }
            More::HasJoin(join, _)
                if mapping.join().is_some_and(|mapped| {
                    if join.child {
                        mapped.parent_of(&join.ty).is_some()
                    } else {
                        mapped
                            .relations
                            .iter()
                            .any(|(parent, _)| parent == &join.ty)
                    }
                }) =>
            {
                walk(&join.query, None, false, reached, mapping, inspect)?;
            }
            _ => {}
        },
        _ => {}
    }
    Ok(())
}
