//! Convert radial thresholds and build the leaf query for a vector.

use std::sync::Arc;

use lucene_search::Clause;
use lucene_search::extended_query::{DocumentClause, ExtendedQuery};
use lucene_search::knn_search::{KnnLeafKind, KnnLeafQuery};
use lucene_search::values_source;

use super::{
    Engine, Failure, Knn, Mode, QueryContext, byte, check, engine, exact, ignored, illegal, nested,
    nothing, stats,
};
use crate::lucene_query::build;
use crate::mapping::Space;

/// The score a document must reach for `mode` in `space`, as the plugin
/// translates a distance to the space's Lucene score. The Faiss engine's
/// inner-product distance is the negated product; the Lucene engine's is the product.
pub(super) fn threshold(mode: Mode, space: Space, engine: Engine) -> Result<f32, Failure> {
    let name = space.name();
    match (mode, space) {
        // ALLOC: error path; one message with the fixed space name.
        (Mode::MinScore(score), Space::L2 | Space::CosineSimil) if score > 1.0 => Err(illegal(
            format!("[knn] requires score to be in the range [0, 1] for space type: {name}"),
        )),
        (Mode::MinScore(score), _) => Ok(score),
        // ALLOC: error path; one message with the fixed space name.
        (Mode::MaxDistance(d), Space::L2 | Space::CosineSimil) if d < 0.0 => Err(illegal(format!(
            "[knn] requires distance to be non-negative for space type: {name}"
        ))),
        (Mode::MaxDistance(d), Space::L2) => Ok(1.0 / (1.0 + d)),
        (Mode::MaxDistance(d), Space::CosineSimil) => Ok((2.0 - d) / 2.0),
        // The distance is the inner product itself, as the space scores it:
        // one plus a positive product, one over one minus a negative one.
        (Mode::MaxDistance(d), Space::InnerProduct) if engine == Engine::Faiss => {
            // Faiss's distance is the negated product: a document passes when its
            // product is at least `-d` (recorded over `ivf` and `hnsw`).
            Ok(if d >= 0.0 { 1.0 / (1.0 + d) } else { 1.0 - d })
        }
        (Mode::MaxDistance(d), Space::InnerProduct) if d >= 0.0 => Ok(d + 1.0),
        (Mode::MaxDistance(d), Space::InnerProduct) => Ok(1.0 / (1.0 - d)),
        // ALLOC: error path; one fixed message.
        (Mode::TopK(_), _) => Err(illegal("[knn] a top-k query has no threshold".to_owned())),
    }
}

/// The mode the graph is walked in. A `knn_score` script scores every
/// document its filter matches, as Java's script does: the walk keeps all,
/// and the script's `min_score` floors the boosted score once the query runs.
pub(super) fn walk(knn: &Knn) -> Mode {
    match knn.script_space {
        Some(_) => Mode::MinScore(0.0),
        None => knn.mode,
    }
}

/// The name the plugin gives a query's mode in its parameter-combination messages.
pub(super) fn mode_name(mode: &Mode) -> &'static str {
    match mode {
        Mode::TopK(_) => "k",
        Mode::MinScore(_) => "min_score",
        Mode::MaxDistance(_) => "max_distance",
    }
}

/// A `knn` query of `min_score` or `max_distance`: every document scoring at
/// least the threshold, found segment by segment, `filter` applied while the
/// graph is walked.
pub(crate) fn radial(knn: &Knn, cx: &QueryContext<'_>) -> Result<Clause, Failure> {
    // `context.fieldMapper` is read before `ignore_unmapped`.
    cx.field(&knn.field)?;
    if ignored(knn, cx) {
        return Ok(nothing(&[]));
    }
    let scope = cx.knn.and_then(|r| r.scope(knn));
    let field = check(knn, cx, scope)?;
    if field.exact_only {
        return exact::query(knn, field, cx, scope);
    }
    let walk = walk(knn);
    let min_score = threshold(walk, field.space, field.engine)?;
    if knn.script_space.is_none() {
        stats::record(knn.mode, knn.filter.is_some());
    }
    let beam = super::native_params::faiss_ef_search(knn, field);
    let leaf = KnnLeafQuery::new(
        knn.field.clone(),
        byte::target_of(knn, cx),
        KnnLeafKind::Radial { min_score },
    )
    .map_err(engine)?
    .with_native_ef_search(beam);
    // ALLOC: one key a radial query, from the field, the walk and the vector.
    let key = format!("knn:{}:{:?}:{beam:?}:{:?}", knn.field, walk, knn.vector);
    // ALLOC: one box a radial query.
    let mut clause = DocumentClause::new(key, Arc::new(leaf));
    if let Some(filter) = &knn.filter {
        let filter = build(filter, cx)?;
        clause = clause.with_filter(
            match scope.filter(|_| cx.mapping.nested_parent(&knn.field).is_some()) {
                Some(path) => nested::Parents::of(cx.mapping, path).children_of(filter),
                None => filter,
            },
        );
    }
    // ALLOC: one box a radial query.
    let clause = Clause::Extended(Box::new(ExtendedQuery::Document(clause)));
    Ok(match (knn.script_space, knn.mode) {
        (Some(_), Mode::MinScore(floor)) => exact::floored(clause, values_source::scores(), floor),
        _ => clause,
    })
}
