//! Bounded first-pass depth, kept separate from the final hit count.

use oss_blob::BlobStore;

use super::{Engine, Failure, Knn, Mode, illegal};
use crate::OpenShard;
use crate::dsl::SearchSource;
use crate::dsl::queries::knn::MethodParameters;
use crate::dsl::queries::knn::{MAX_K, Rescore};

/// The first pass is bounded by the same maximum as the existing final-k queue.
const MAX_CANDIDATES: usize = MAX_K;

/// HNSW candidate depth. Full-float graph candidates already have exact scores,
/// so the engine's final-k reduction also performs their rescore reduction.
pub(super) fn candidates(knn: &Knn, k: usize, mapped: Option<usize>) -> Result<usize, Failure> {
    let ef = knn
        .method_parameters
        .as_ref()
        .and_then(|m| m.ef_search)
        .and_then(|n| usize::try_from(n).ok())
        .or(mapped)
        .unwrap_or(k);
    if ef > MAX_CANDIDATES {
        // ALLOC: error path; one bounded refusal message.
        return Err(illegal(format!(
            "[knn] ef_search above [{MAX_CANDIDATES}] is not supported by this node"
        )));
    }
    // Stock's explicitly enabled first pass: ceil(k * factor), clamped to
    // [100, 10000]. Explicit false and absence leave the existing default alone.
    let factor = match knn.rescore {
        None | Some(Rescore::Disabled) => None,
        Some(Rescore::Factor(factor)) => Some(factor),
        Some(Rescore::Default) => Some(match knn.vector.len() {
            0..768 => 3.0,
            768..1000 => 2.0,
            _ => 1.0,
        }),
    };
    let first = factor.map_or(k, |factor| {
        ((k as f32 * factor).ceil() as usize).clamp(100, MAX_CANDIDATES)
    });
    Ok(k.max(ef).max(first))
}

/// Refuse controls whose selected storage/query route cannot apply them.
pub(super) fn check_context(knn: &Knn, field: super::KnnField, model: bool) -> Result<(), Failure> {
    if field.byte
        && knn.script_space.is_none()
        && (knn.rescore.is_some()
            || field.ef_search.is_some()
            || knn
                .method_parameters
                .as_ref()
                .is_some_and(|m| m.ef_search.is_some()))
    {
        return Err(crate::lucene_query::unsupported(
            "query controls over byte vectors: candidate-depth and rerank controls are supported only over full-float HNSW on this node",
        ));
    }
    let requested = knn.rescore.is_some()
        || field.ef_search.is_some()
        || knn
            .method_parameters
            .as_ref()
            .is_some_and(|m| m.ef_search.is_some());
    if !model
        && (field.engine != Engine::Lucene || !field.controls_qualified)
        && knn.script_space.is_none()
        && requested
    {
        return Err(crate::lucene_query::unsupported(
            "HNSW query controls require explicit [lucene] full-float storage: implicit/default, [faiss], non-float or encoded mappings are unqualified for these controls; native Faiss tuning is not implemented; reindex with an explicit Lucene method",
        ));
    }
    if knn.rescore.is_some() && (model || !matches!(knn.mode, Mode::TopK(_))) {
        return Err(crate::lucene_query::unsupported(
            "query-level [rescore] outside full-float HNSW top-k; model codec reranking and radial traversal are not query-controlled",
        ));
    }
    if model {
        return Ok(());
    }
    if let Mode::TopK(k) = knn.mode {
        candidates(knn, k, field.ef_search)?;
    } else if field.ef_search.is_some() && knn.script_space.is_none() {
        // ALLOC: one bounded refusal reason.
        return Err(illegal("mapping [ef_search] for radial search is not supported by this node: its Lucene-backed radial query has no search-depth control".to_owned()));
    }
    Ok(())
}

/// Scratch reserved for explicit search controls before the engine allocates.
/// The frontier can grow to the graph's size (NeighborQueue.add is unbounded),
/// while result queues hold candidates per segment. Include doubling slack,
/// visited/filter bits, field names and cloned target buffers conservatively.
pub(crate) fn reserved<S: BlobStore + 'static>(
    source: &SearchSource,
    shard: &OpenShard<S>,
) -> usize {
    if source.query.is_none() {
        return 0;
    }
    let docs = usize::try_from(shard.reader.max_doc()).unwrap_or(usize::MAX);
    let segments = shard.reader.segment_readers().len().max(1);
    let mut bytes = 0usize;
    let mut reserve = |knn: &Knn, _: Option<&str>| {
        let Mode::TopK(k) = knn.mode else { return };
        let Some(field) = shard.meta.mapping.get(&knn.field).and_then(|f| f.knn) else {
            return;
        };
        // Stored qualification already excludes models, byte/typed formats
        // and every non-plain engine, encoder or mode.
        if !field.controls_qualified
            || usize::try_from(field.dimension).ok() != Some(knn.vector.len())
        {
            return;
        }
        let mapped = field.ef_search;
        let ef = knn
            .method_parameters
            .as_ref()
            .is_some_and(|m| m.ef_search.is_some());
        if !ef && matches!(knn.rescore, None | Some(Rescore::Disabled)) && mapped.is_none() {
            return;
        }
        let Ok(depth) = candidates(knn, k, mapped) else {
            return;
        };
        let leaf = depth
            .min(docs)
            .saturating_mul(64)
            .saturating_add(knn.vector.len().saturating_mul(16))
            .saturating_add(knn.field.len().saturating_mul(4))
            // Native graph max_conn is at most512. Bulk nodes/scores need8192B;
            // include graph neighbor decoding and capacity slack as well.
            .saturating_add(32 << 10);
        bytes = bytes
            .saturating_add(docs.saturating_mul(32))
            .saturating_add(leaf.saturating_mul(segments));
    };
    visit_prepared(source, &mut reserve);
    bytes
}

fn visit_prepared(source: &SearchSource, visitor: &mut dyn FnMut(&Knn, Option<&str>)) {
    let Some(query) = source.query.as_ref() else {
        return;
    };
    if let Some(hybrid) = crate::hybrid::of(source) {
        for query in &hybrid.queries {
            super::visit(query, None, visitor);
            // Mirrors hybrid::narrowed without cloning before admission:
            // direct k-NN takes the filter inside its unprepared filter;
            // every other subquery gets a bool filter prepared at root scope.
            if !matches!(query, crate::dsl::Query::More(m) if matches!(m.as_ref(), crate::dsl::queries::More::Knn(_)))
                && let Some(filter) = &hybrid.filter
            {
                super::visit(filter, None, visitor);
            }
        }
    } else {
        super::visit(query, None, visitor);
    }
}

/// Explicit Lucene controls cannot use the existing unqualified explanation tree.
/// Check before hybrid shared preparation or ordinary vector warming.
pub(crate) fn refuse_explain(
    source: &SearchSource,
    mapping: &crate::mapping::Mapping,
) -> Result<(), Failure> {
    if !source.explain {
        return Ok(());
    }
    let mut unsupported = false;
    visit_prepared(source, &mut |knn, _| {
        let Some(field) = mapping.get(&knn.field).and_then(|f| f.knn) else {
            return;
        };
        unsupported |= field.controls_qualified
            && !field.byte
            && matches!(knn.mode, Mode::TopK(_))
            && (knn.rescore.is_some()
                || field.ef_search.is_some()
                || knn
                    .method_parameters
                    .as_ref()
                    .is_some_and(|m| m.ef_search.is_some()));
    });
    if unsupported {
        Err(crate::lucene_query::unsupported(
            "[explain] with Lucene HNSW query controls: the rescore/candidate explanation tree",
        ))
    } else {
        Ok(())
    }
}

/// `method_parameters` against a Lucene `hnsw` field: only `ef_search`, and
/// only for a top-k search, is a parameter of that combination.
pub(super) fn check_method(
    knn: &Knn,
    method: &MethodParameters,
    engine: Engine,
) -> Result<(), Failure> {
    let radial = !matches!(knn.mode, Mode::TopK(_));
    if radial && method.ef_search.is_some() && engine == Engine::Faiss {
        // ALLOC: error path; one bounded refusal message.
        return Err(illegal("[ef_search] for radial search over [faiss] is not supported by this node: its Lucene-backed radial query has no search-depth control".to_owned()));
    }
    // ALLOC: error path; at most two names.
    let mut unknown = Vec::new();
    if radial && method.ef_search.is_some() {
        unknown.push("ef_search");
    }
    if method.nprobes.is_some() {
        unknown.push("nprobes");
    }
    let [only] = unknown.as_slice() else {
        if unknown.is_empty() {
            return Ok(());
        }
        return Err(Failure::plain(
            "illegal_argument_exception",
            "several unknown [knn] method parameters are not supported by this node yet",
        ));
    };
    let mode = match knn.mode {
        Mode::TopK(_) => "k",
        Mode::MinScore(_) => "min_score",
        Mode::MaxDistance(_) => "max_distance",
    };
    // ALLOC: error path; one message.
    Err(illegal(format!(
        "Parameters not valid for [{}]:[hnsw]:[{mode}] combination: [Validation Failed: 1: \
         Unknown parameter '{only}' found;]",
        engine.name()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::queries::knn::MethodParameters;

    fn query(dimension: usize, k: usize, rescore: Option<Rescore>, ef: Option<i32>) -> Knn {
        Knn {
            field: "v".to_owned(),
            vector: vec![0.1; dimension],
            mode: Mode::TopK(k),
            filter: None,
            boost: 1.0,
            ignore_unmapped: false,
            method_parameters: ef.map(|ef_search| MethodParameters {
                ef_search: Some(ef_search),
                nprobes: None,
            }),
            rescore,
            expand_nested_docs: false,
            script_space: None,
        }
    }

    // docs/specs/knn-hnsw-controls AC-2
    #[test]
    fn byte_admission_names_the_unserved_type_for_each_control_alone() {
        let field = super::super::KnnField::named(3, None, Some("lucene")).with_byte(true);
        check_context(&query(3, 3, None, None), field, false).expect("untuned byte route");
        for q in [
            query(3, 3, Some(Rescore::Disabled), None),
            query(3, 3, Some(Rescore::Default), None),
            query(3, 3, Some(Rescore::Factor(2.0)), None),
            query(3, 3, None, Some(4)),
        ] {
            let error = check_context(&q, field, false).expect_err("byte tuning is unserved");
            assert_eq!(error.kind, "illegal_argument_exception");
            assert!(
                error
                    .reason
                    .starts_with("query controls over byte vectors:")
            );
        }
        let mapped = super::super::KnnField {
            ef_search: Some(128),
            ..field
        };
        let error = check_context(&query(3, 3, None, None), mapped, false)
            .expect_err("mapping depth alone is also unserved");
        assert!(
            error
                .reason
                .starts_with("query controls over byte vectors:")
        );
        let mut exact = query(3, 3, None, None);
        exact.mode = Mode::MinScore(0.0);
        exact.script_space = Some(crate::mapping::Space::L2);
        check_context(&exact, mapped, false).expect("exact scoring does not tune the graph");
    }

    // docs/specs/knn-hnsw-controls AC-2
    #[test]
    fn mapping_depth_and_rescore_follow_the_stored_method_and_query_mode() {
        for engine in [None, Some("faiss")] {
            let field = super::super::KnnField {
                ef_search: Some(128),
                ..super::super::KnnField::named(3, None, engine)
            };
            let error = check_context(&query(3, 3, None, None), field, false)
                .expect_err("legacy mapping depth is not silently ignored");
            assert!(
                error
                    .reason
                    .contains("require explicit [lucene] full-float storage")
            );
        }
        let field = super::super::KnnField::named(3, None, Some("lucene"));
        let mut radial = query(3, 3, None, None);
        radial.mode = Mode::MaxDistance(1.0);
        check_context(&radial, field, false).expect("untuned radial route");
        let mapped = super::super::KnnField {
            ef_search: Some(128),
            ..field
        };
        check_context(&query(3, 3, None, None), mapped, false)
            .expect("qualified top-k mapping depth");
        let error = check_context(&radial, mapped, false).expect_err("radial mapping depth");
        assert!(
            error
                .reason
                .contains("mapping [ef_search] for radial search")
        );
        let model = super::super::KnnField::named(3, None, Some("faiss"));
        check_context(&query(3, 3, None, None), model, true).expect("untuned trained model");
        for rescore in [Rescore::Disabled, Rescore::Default, Rescore::Factor(2.0)] {
            let error = check_context(&query(3, 3, Some(rescore), None), model, true)
                .expect_err("model codec reranking is unserved");
            assert!(error.reason.contains("model codec reranking"));
            radial.rescore = Some(rescore);
            let error = check_context(&radial, field, false).expect_err("radial rescore");
            assert!(
                error
                    .reason
                    .contains("radial traversal are not query-controlled")
            );
        }
    }

    #[test]
    fn stock_boolean_defaults_depend_on_dimension_and_an_object_keeps_its_factor() {
        // RescoreContext at the pinned stock revision: dimension breakpoints
        // 768 and 1000, min first pass 100, max first pass 10000.
        for (dimension, expected) in [
            (8, 300),
            (767, 300),
            (768, 200),
            (999, 200),
            (1000, 100),
            (16000, 100),
        ] {
            assert_eq!(
                candidates(
                    &query(dimension, 100, Some(Rescore::Default), None),
                    100,
                    None
                )
                .expect("depth"),
                expected
            );
            assert_eq!(
                candidates(
                    &query(dimension, 100, Some(Rescore::Factor(1.0)), None),
                    100,
                    None
                )
                .expect("depth"),
                100
            );
        }
        assert_eq!(
            candidates(&query(8, 1, Some(Rescore::Default), None), 1, None).expect("minimum"),
            100
        );
        assert_eq!(
            candidates(
                &query(8, 10000, Some(Rescore::Factor(100.0)), None),
                10000,
                None
            )
            .expect("maximum"),
            10000
        );
    }

    #[test]
    fn query_depth_overrides_mapping_depth_and_never_replaces_final_k() {
        assert_eq!(
            candidates(&query(8, 100, None, None), 100, None).expect("legacy default"),
            100
        );
        assert_eq!(
            candidates(&query(8, 100, Some(Rescore::Disabled), None), 100, None).expect("disabled"),
            100
        );
        assert_eq!(
            candidates(&query(8, 100, None, None), 100, Some(2048)).expect("mapping"),
            2048
        );
        assert_eq!(
            candidates(&query(8, 100, None, Some(1)), 100, Some(2048)).expect("k floor"),
            100
        );
        assert_eq!(
            candidates(&query(8, 100, None, Some(10000)), 100, Some(2048)).expect("query override"),
            10000
        );
        assert!(candidates(&query(8, 100, None, Some(10001)), 100, None).is_err());
        assert!(candidates(&query(8, 100, None, None), 100, Some(10001)).is_err());
        assert_eq!(
            candidates(&query(8, 100, None, Some(200)), 100, Some(10001))
                .expect("bounded override"),
            200
        );
    }
}
