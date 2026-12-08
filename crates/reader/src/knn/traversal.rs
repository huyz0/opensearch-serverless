//! Validate inline queries without widening prepared top-k support.

use super::{Failure, Knn, Mode, Query, QueryContext, check, ignored, threshold};
use crate::dsl::queries::More;
use crate::mapping::{Engine, KnnField, Mapping};

pub(super) fn validate(query: &Query, cx: &QueryContext<'_>) -> Result<(), Failure> {
    validate_with_preparation(query, cx, true)
}

pub(super) fn validate_with_preparation(
    query: &Query,
    cx: &QueryContext<'_>,
    prepared: bool,
) -> Result<(), Failure> {
    walk(
        query,
        None,
        prepared,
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

/// The vector fields the legacy warm path must cover, including radial
/// queries built inside another query's filter.
pub(super) fn warm_fields<'q>(
    query: &'q Query,
    mapping: &'q Mapping,
    mut visit: impl FnMut(&'q str),
) {
    let _ = walk(
        query,
        None,
        true,
        true,
        mapping,
        &mut |knn, _, prepared, reached| {
            if !executes(knn, prepared, reached) {
                return Ok::<_, std::convert::Infallible>(false);
            }
            let name = mapping.alias_target(&knn.field).unwrap_or(&knn.field);
            let Some(field) = mapping.get(name).and_then(|field| field.knn) else {
                return Ok(false);
            };
            if field.engine != Engine::Extended && !field.exact_only {
                visit(name);
            }
            Ok(true)
        },
    );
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
        threshold(knn.mode, field.space, field.engine)?;
    }
    Ok(true)
}

/// `prepared` mirrors the existing executor visitor; `reached` tracks the
/// query builder, which can skip nested and join children before building.
fn walk<'q, E>(
    query: &'q Query,
    scope: Option<&str>,
    prepared: bool,
    reached: bool,
    mapping: &Mapping,
    inspect: &mut impl FnMut(&'q Knn, Option<&str>, bool, bool) -> Result<bool, E>,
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

pub(super) fn check_extended(
    knn: &Knn,
    scope: Option<&str>,
    cx: &QueryContext<'_>,
    field: KnnField,
) -> Result<(), Failure> {
    // Only an IVF field is searched per parent, and only for top-k: Disk
    // HNSW's walk has no parent diversification, and the radial search of
    // children is not checked against parents.
    let nested = scope.is_some() || cx.mapping.nested_parent(&knn.field).is_some();
    if field.engine == Engine::Extended
        && ((nested && (field.disk_hnsw || !matches!(knn.mode, Mode::TopK(_))))
            || (knn.method_parameters.is_some() && !matches!(knn.mode, Mode::TopK(_)))
            || knn.script_space.is_some()
            || knn.expand_nested_docs)
    {
        // ALLOC: one static error message.
        return Err(crate::lucene_query::unsupported(
            "extended k-NN serves plain top-k only",
        ));
    }
    Ok(())
}

pub(super) fn uses_legacy_warm(query: &Query, cx: &QueryContext<'_>) -> bool {
    let mut warm = false;
    super::visit(query, None, &mut |knn, _| {
        warm |= cx
            .mapping
            .get(&knn.field)
            .and_then(|field| field.knn)
            .is_none_or(|field| field.engine != Engine::Extended);
    });
    warm
}

pub(super) fn require_disk_staging(
    nodes: &[&Knn],
    mapping: &Mapping,
    cache: &lucene_store::PageCache,
) -> Result<(), Failure> {
    if !crate::prefetch::stages_disk_hnsw(cache)
        && nodes.iter().any(|knn| {
            mapping
                .get(&knn.field)
                .and_then(|field| field.knn)
                .is_some_and(|field| field.disk_hnsw)
        })
    {
        return Err(crate::lucene_query::unsupported(
            "Disk HNSW search requires serverless.page_cache.disk_hnsw_spill_bytes on the reader",
        ));
    }
    Ok(())
}

/// The memory native ANN needs beyond the collector's ordinary hits.
pub fn native_ann_bytes<S: oss_blob::BlobStore + 'static>(
    source: &crate::dsl::SearchSource,
    shard: &crate::OpenShard<S>,
) -> usize {
    let hybrid = crate::hybrid::of(source);
    if source.explain && hybrid.is_some() {
        // Explanation preflight refuses the vector clauses before they run.
        return 0;
    }
    let stages_disk = crate::prefetch::stages_disk_hnsw(shard.directory.cache());
    let mapping = &shard.meta.mapping;
    let leaves = shard.reader.segment_readers();
    let docs = usize::try_from(shard.reader.max_doc()).unwrap_or(0);
    let mut kept = 0usize;
    let mut scratch = 0usize;
    let mut charge = |query: &Query, copies: usize| {
        super::visit(query, None, &mut |knn, _| {
            let Mode::TopK(k) = knn.mode else { return };
            let name = mapping.alias_target(&knn.field).unwrap_or(&knn.field);
            let Some(field) = mapping.get(name).and_then(|field| field.knn) else {
                return;
            };
            if field.engine != Engine::Extended || (field.disk_hnsw && !stages_disk) {
                return;
            }
            // Leaf scratch is reused sequentially. Each prepared query keeps
            // its score map and segment offsets while the next query runs.
            let k = k.min(docs);
            kept = kept.saturating_add(retained_knn_bytes(k, leaves.len()).saturating_mul(copies));
            let dim = knn.vector.len();
            let (leaf_bytes, merged_hits) =
                leaves.iter().fold((0usize, 0usize), |(peak, total), leaf| {
                    let max_doc = usize::try_from(leaf.max_doc).unwrap_or(0);
                    let hits = leaf_k_upper(k).min(max_doc);
                    let bytes = if field.disk_hnsw {
                        let live = usize::try_from(leaf.num_docs()).unwrap_or(0);
                        disk_leaf_bytes(k, dim, max_doc, max_doc.saturating_sub(live))
                    } else {
                        ivf_leaf_bytes(hits, dim, max_doc)
                    };
                    (
                        peak.max(bytes),
                        total.saturating_add(hits.saturating_mul(16).saturating_add(256)),
                    )
                });
            scratch = scratch.max(leaf_bytes.saturating_add(merged_hits));
        });
    };
    if let Some(hybrid) = hybrid {
        for query in &hybrid.queries {
            charge(query, 1);
        }
        if let Some(filter) = &hybrid.filter {
            // The shared filter is cloned into each prepared sub-query.
            charge(filter, hybrid.queries.len());
        }
    } else if let Some(query) = &source.query {
        charge(query, 1);
    }
    kept.saturating_add(scratch)
}

fn retained_knn_bytes(k: usize, leaves: usize) -> usize {
    // DocAndScoreQuery keeps a segment start and document base for every
    // leaf, including those with no hits. Allow for copies in query building.
    k.saturating_mul(64)
        .saturating_add(leaves.saturating_add(1).saturating_mul(64))
        .saturating_add(256)
}

fn leaf_k_upper(k: usize) -> usize {
    // Lucene's leaf depth is k*p + 16*sqrt(k*p*(1-p)), for p in [0, 1].
    k.saturating_add(k.isqrt().saturating_add(1).saturating_mul(8))
}

fn disk_leaf_bytes(k: usize, dim: usize, docs: usize, deleted: usize) -> usize {
    if k == 0 || docs == 0 {
        return 0;
    }
    // The disk collector may start at eight times that, then add one place
    // per deleted node encountered, with growth capped by the field's size.
    let leaf_k = leaf_k_upper(k);
    let initial = leaf_k.min(docs).saturating_mul(8);
    let candidates = initial.max(initial.saturating_add(deleted).min(docs));
    // One u64 per 64 visited nodes, up to twice a 12-byte candidate's size
    // for growth, and room for neighbor and exact-score batches.
    docs.div_ceil(64)
        .saturating_mul(8)
        .saturating_add(candidates.saturating_add(1).saturating_mul(24))
        .saturating_add(leaf_k.min(docs).saturating_mul(32))
        .saturating_add(dim.saturating_mul(64))
        .saturating_add(32 << 10)
}

fn ivf_leaf_bytes(leaf_k: usize, dim: usize, docs: usize) -> usize {
    if leaf_k == 0 || docs == 0 {
        return 0;
    }
    // Retries can probe every cluster when deletions exhaust the initial
    // probes. A segment has at most one cluster per vector and each vector
    // can occur in two posting lists. Use maxDoc without opening vector files.
    // The cluster arrays, range batching, scores and live-doc verdicts can
    // otherwise all grow independently of the HTTP result size.
    let entries = docs.saturating_mul(2);
    // The segment-trained codec's calibration tries up to 50 candidates per
    // hit. Reranking holds candidates, bounds and requested ranges together.
    let shortlist = leaf_k.saturating_mul(50).min(entries);
    docs.saturating_mul(96)
        .saturating_add(shortlist.saturating_mul(96))
        .saturating_add(leaf_k.min(docs).saturating_mul(32))
        .saturating_add(dim.saturating_mul(64))
        .saturating_add(32 << 10)
}

#[cfg(test)]
mod tests {
    use super::{disk_leaf_bytes, ivf_leaf_bytes, native_ann_bytes, retained_knn_bytes};

    #[test]
    fn each_small_top_k_map_reserves_its_own_leaf_offsets() {
        let maps = 100usize;
        let leaves = 100usize;
        // Every one-hit map has its own u32 doc bases and usize starts, and
        // query building can hold a clone for each of them.
        let arrays = maps
            .saturating_mul(leaves)
            .saturating_mul(2 * (size_of::<i32>() + size_of::<usize>()));
        assert!(retained_knn_bytes(1, leaves).saturating_mul(maps) >= arrays);
        assert_eq!(
            retained_knn_bytes(1, leaves.saturating_add(1)),
            retained_knn_bytes(1, leaves).saturating_add(64)
        );
    }

    #[test]
    fn warm_fields_include_reached_radial_filters_but_exclude_native_payloads() {
        let mapping = crate::SharedMapping::from_json(
            r#"{"properties":{
                "v":{"type":"knn_vector","dimension":3},
                "radius":{"type":"knn_vector","dimension":3},
                "unrelated":{"type":"knn_vector","dimension":3},
                "native":{"type":"knn_vector","dimension":3,"method":{"engine":"extended","name":"ivf"}}
            }}"#,
        )
        .unwrap();
        let source = crate::dsl::parse_chunks([
            br#"{"query":{"bool":{"should":[
                {"knn":{"v":{"vector":[1,2,3],"k":3,"filter":{"knn":{"radius":{"vector":[1,2,3],"min_score":0.1}}}}}},
                {"knn":{"native":{"vector":[1,2,3],"k":3}}}
            ]}}}"#.as_slice(),
        ])
        .unwrap();
        let mut fields = Vec::new();
        super::warm_fields(source.query.as_ref().unwrap(), &mapping, |name| {
            fields.push(name)
        });
        assert_eq!(fields, ["v", "radius"]);
    }

    #[test]
    fn disk_scratch_counts_the_visited_bits_and_deleted_candidates() {
        let all_live = disk_leaf_bytes(10, 32, 4_096, 0);
        assert_eq!(
            disk_leaf_bytes(10, 32, 4_160, 0),
            all_live.saturating_add(8)
        );
        assert_eq!(
            disk_leaf_bytes(10, 32, 4_096, 100),
            all_live.saturating_add(100 * 24)
        );
        assert_eq!(disk_leaf_bytes(0, 32, 4_096, 100), 0);
    }

    #[test]
    fn ivf_scratch_counts_probes_and_caps_its_shortlist_at_the_posting_count() {
        assert_eq!(ivf_leaf_bytes(1, 32, 0), 0);
        assert!(ivf_leaf_bytes(100, 32, 4_096) > ivf_leaf_bytes(3, 32, 4_096));
        assert!(ivf_leaf_bytes(3, 32, 8_192) > ivf_leaf_bytes(3, 32, 4_096));
        assert_eq!(
            ivf_leaf_bytes(4_096, 32, 4_096),
            ivf_leaf_bytes(10_000, 32, 4_096)
        );
    }

    #[test]
    fn ivf_scratch_is_reserved_for_count_windows_and_hybrid_subqueries() {
        let mut shard = super::super::tests::l2();
        let plain = crate::dsl::parse_chunks([
            br#"{"size":0,"query":{"knn":{"v":{"vector":[1,2,3],"k":3}}}}"#.as_slice(),
        ])
        .unwrap();
        let ordinary_bytes = crate::search::hits_bytes(&plain, &shard);
        assert_eq!(native_ann_bytes(&plain, &shard), 0);
        shard.meta.mapping = std::sync::Arc::new(
            crate::SharedMapping::from_json(
                r#"{"properties":{"v":{"type":"knn_vector","dimension":3,"method":{"engine":"extended","name":"ivf"}}}}"#,
            )
            .unwrap(),
        );
        let native = native_ann_bytes(&plain, &shard);
        assert!(native > 0);
        assert_eq!(
            crate::search::hits_bytes(&plain, &shard),
            ordinary_bytes.saturating_add(native)
        );
        let hybrid = crate::dsl::parse_chunks([
            br#"{"size":0,"query":{"hybrid":{"queries":[{"knn":{"v":{"vector":[1,2,3],"k":3}}},{"match_all":{}}]}}}"#.as_slice(),
        ])
        .unwrap();
        assert_eq!(native_ann_bytes(&hybrid, &shard), native);
        let mut shared = crate::dsl::parse_chunks([
            br#"{"size":0,"query":{"hybrid":{"queries":[{"match_all":{}},{"match_all":{}}],"filter":{"knn":{"v":{"vector":[1,2,3],"k":3}}}}}}"#.as_slice(),
        ])
        .unwrap();
        // Both prepared Boolean queries keep their top-k maps.
        assert_eq!(
            native_ann_bytes(&shared, &shard),
            native.saturating_add(retained_knn_bytes(3, shard.reader.segment_readers().len()))
        );
        shared.explain = true;
        assert_eq!(native_ann_bytes(&shared, &shard), 0);
    }
}
