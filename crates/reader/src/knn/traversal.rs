//! Validate inline queries without widening prepared top-k support.

use super::{Failure, Knn, Mode, Query, QueryContext, check, ignored, threshold};
use crate::dsl::queries::More;

pub(super) fn validate(query: &Query, cx: &QueryContext<'_>) -> Result<(), Failure> {
    walk(query, None, true, true, cx)
}

fn validate_node(
    knn: &Knn,
    scope: Option<&str>,
    prepared: bool,
    reached: bool,
    cx: &QueryContext<'_>,
) -> Result<bool, Failure> {
    // Prepared top-k nodes run even if an enclosing nested builder later
    // skips its child. Radial nodes only run where the builder reaches them.
    let executes = reached || (prepared && matches!(knn.mode, Mode::TopK(_)));
    if !executes {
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
fn walk(
    query: &Query,
    scope: Option<&str>,
    prepared: bool,
    reached: bool,
    cx: &QueryContext<'_>,
) -> Result<(), Failure> {
    match query {
        Query::Named(n) => walk(&n.query, scope, prepared, reached, cx)?,
        Query::Bool(b) => {
            for child in b
                .must
                .iter()
                .chain(&b.should)
                .chain(&b.must_not)
                .chain(&b.filter)
            {
                walk(child, scope, prepared, reached, cx)?;
            }
        }
        Query::More(more) => match more.as_ref() {
            More::Knn(knn) => {
                if validate_node(knn, scope, prepared, reached, cx)?
                    && let Some(filter) = &knn.filter
                {
                    walk(filter, None, false, true, cx)?;
                }
            }
            More::ConstantScore { filter, .. } => walk(filter, scope, prepared, reached, cx)?,
            More::DisMax { queries, .. } => {
                for query in queries {
                    walk(query, scope, prepared, reached, cx)?;
                }
            }
            More::FunctionScore(fs, _) => {
                if let Some(query) = &fs.query {
                    walk(query, scope, prepared, reached, cx)?;
                }
                for entry in &fs.functions {
                    if let Some(filter) = &entry.filter {
                        walk(filter, None, false, reached, cx)?;
                    }
                }
            }
            More::Nested(n, _) => walk(
                &n.query,
                prepared.then_some(n.path.as_str()),
                prepared,
                reached && cx.mapping.is_nested(&n.path),
                cx,
            )?,
            More::Boosting {
                positive, negative, ..
            } => {
                walk(positive, None, false, reached, cx)?;
                walk(negative, None, false, reached, cx)?;
            }
            More::HasJoin(join, _)
                if cx.mapping.join().is_some_and(|mapped| {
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
                walk(&join.query, None, false, reached, cx)?;
            }
            _ => {}
        },
        _ => {}
    }
    Ok(())
}
