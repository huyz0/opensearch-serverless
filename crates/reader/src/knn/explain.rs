//! `explain` of a lone top-k `knn` query over a Faiss `l2` field, as the
//! plugin's `KNNWeight.explain` wrote it in the stock 3.10.0 recording
//! (fixtures/compat/knn-options/knn-faiss-search.json). A filter, a radial
//! search, another space or another engine explain differently and are not
//! recorded, so they keep the refusal.

use lucene_search::Explanation;

use super::Engine;
use crate::dsl::Query;
use crate::dsl::queries::More;
use crate::dsl::queries::knn::Mode;
use crate::lucene_query::QueryContext;
use crate::mapping::Space;

/// Whether `query` is one `knn` top-k query this module explains.
pub fn serves(query: Option<&Query>, cx: &QueryContext<'_>) -> bool {
    let Some(Query::More(more)) = query else {
        return false;
    };
    let More::Knn(knn) = more.as_ref() else {
        return false;
    };
    let field = cx.mapping.get(&knn.field).and_then(|f| f.knn);
    matches!(knn.mode, Mode::TopK(_))
        && knn.filter.is_none()
        && knn.rescore.is_none()
        && (knn.boost - 1.0).abs() == 0.0
        && field.is_some_and(|f| f.engine == Engine::Faiss && f.space == Space::L2)
}

/// The distance whose score is `score`. Several `f32` distances round to one
/// score, so of those a few steps either side of the exact inverse that score
/// the same, the one written in the fewest digits is taken: the distance a
/// client sent in is rarely a long fraction.
fn distance_of(score: f32) -> f32 {
    let exact = (1.0 / f64::from(score) - 1.0) as f32;
    let at = exact.to_bits();
    // ALLOC: sixteen candidates at most.
    (at.saturating_sub(8)..=at.saturating_add(8))
        .map(f32::from_bits)
        .filter(|d| d.is_finite() && *d >= 0.0 && 1.0 / (1.0 + *d) == score)
        // ALLOC: one short string a candidate.
        .min_by_key(|d| format!("{d}").len())
        .unwrap_or(exact)
}

/// The explanation of a hit scored `score`: the plugin keeps no distance, so
/// the raw distance is read back from the score `1 / (1 + distance)`.
pub fn explain(score: f32) -> Explanation {
    let raw = distance_of(score);
    let mut leaf = Explanation::match_(
        score,
        "the type of knn search executed at leaf was Approximate-NN with vectorDataType = FLOAT, \
         spaceType = l2 where score is computed as `1 / (1 + rawScore)` from:",
    );
    // ALLOC: one detail a hit.
    leaf.details = vec![Explanation::match_(
        raw,
        "rawScore, returned from FAISS library",
    )];
    let mut root = Explanation::match_(score, "the type of knn search executed was Approximate-NN");
    // ALLOC: one detail a hit.
    root.details = vec![leaf];
    root
}
