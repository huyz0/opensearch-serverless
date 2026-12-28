//! Candidate breadth for Lucene HNSW and its per-request memory reservation.

use super::{Engine, Failure, Knn, KnnField, Mode, More, Query, visit};
use crate::IndexInfo as _;
use crate::SearchShard;
use crate::dsl::queries::knn::{MAX_K, Rescore};
use crate::mapping::Mapping;

/// Candidate breadth policy shared by search admission and execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchEffort {
    /// Honor any explicit query effort, then the captured index setting.
    Configured(Option<usize>),
    /// Use the original `k` beam for a scroll opened before effort support.
    Legacy,
}

impl From<Option<usize>> for SearchEffort {
    fn from(value: Option<usize>) -> Self {
        Self::Configured(value)
    }
}

/// `index.knn.algo_param.ef_search`: the index's HNSW search effort, the
/// key the descriptor's settings name it by.
const KNN_EF_SEARCH: &str = "index.knn.algo_param.ef_search";

/// The index's configured effort, shared by admission and execution.
pub fn index_effort<T: oss_types::settings::Source + ?Sized>(settings: &T) -> Option<usize> {
    settings
        .value(KNN_EF_SEARCH)?
        .trim()
        .parse::<i32>()
        .ok()
        .filter(|&effort| effort >= 2)
        .and_then(|effort| usize::try_from(effort).ok())
}

/// Stock's Lucene query factory uses the larger candidate width and merges
/// the scored candidates back down to the requested number of hits.
pub(super) fn candidates(knn: &Knn, k: usize, field: KnnField, effort: SearchEffort) -> usize {
    let SearchEffort::Configured(index_effort) = effort else {
        return k;
    };
    if field.engine != Engine::Lucene || field.exact_only {
        return k;
    }
    let effort = knn
        .method_parameters
        .as_ref()
        .and_then(|method| method.ef_search)
        .and_then(|value| usize::try_from(value).ok())
        .or(index_effort)
        .unwrap_or(k);
    let first = if field.supports_rescore {
        first_pass(knn.rescore, knn.vector.len(), k)
    } else {
        k
    };
    k.max(effort).max(first)
}

// ARITH: k is at most 10,000 and the factor is at most 100. Stock multiplies as f32.
#[allow(clippy::arithmetic_side_effects)]
fn first_pass(rescore: Option<Rescore>, dimensions: usize, k: usize) -> usize {
    let factor = match rescore {
        None | Some(Rescore::Disabled) => return k,
        Some(Rescore::Enabled(Some(factor))) => factor,
        Some(Rescore::Enabled(None)) => match dimensions {
            0..768 => 3.0,
            768..1000 => 2.0,
            _ => 1.0,
        },
    };
    ((k as f32 * factor).ceil() as usize).clamp(100, MAX_K)
}

fn widened(knn: &Knn, mapping: &Mapping, effort: SearchEffort) -> Option<usize> {
    let Mode::TopK(k) = knn.mode else {
        return None;
    };
    let field = lucene_field(knn, mapping)?;
    if usize::try_from(field.dimension).ok() != Some(knn.vector.len()) {
        return None;
    }
    let width = candidates(knn, k, field, effort);
    (width > k).then_some(width)
}

fn lucene_field(knn: &Knn, mapping: &Mapping) -> Option<KnnField> {
    let name = mapping.alias_target(&knn.field).unwrap_or(&knn.field);
    if mapping.model_of(name).is_some() {
        return None;
    }
    mapping
        .get(name)
        .and_then(|field| field.knn)
        .filter(|field| field.engine == Engine::Lucene && !field.exact_only)
}

/// Whether execution needs the configured index effort for at least one clause.
pub fn needs_index_effort(source: &crate::dsl::SearchSource, mapping: &Mapping) -> bool {
    let Some(query) = &source.query else {
        return false;
    };
    let hybrid = crate::hybrid::of(source);
    // Hybrid explanation rejects prepared vector clauses before executing them.
    if source.explain && hybrid.is_some() {
        return false;
    }
    let mut needed = false;
    let mut check = |query: &Query| {
        visit(query, None, &mut |knn, _| {
            needed |= matches!(knn.mode, Mode::TopK(_))
                && knn
                    .method_parameters
                    .as_ref()
                    .and_then(|params| params.ef_search)
                    .is_none()
                && lucene_field(knn, mapping).is_some();
        });
    };
    if let Some(hybrid) = hybrid {
        hybrid.queries.iter().for_each(&mut check);
        if let Some(filter) = &hybrid.filter {
            check(filter);
        }
    } else {
        check(query);
    }
    if !needed {
        return false;
    }
    let analyzer = lucene_analysis::Analyzer::standard(None);
    let cx = super::QueryContext {
        mapping,
        analyzer: &analyzer,
        max_doc: 0,
        knn: None,
        pinned: None,
        custom: None,
        now_millis: None,
        shard: None,
        volatile: None,
        unmapped: crate::unmapped::Unmapped::Lenient,
    };
    let valid = |query: &Query| super::traversal::validate(query, &cx).is_ok();
    match hybrid {
        Some(hybrid) => {
            hybrid.queries.iter().all(valid)
                && hybrid.filter.as_ref().is_none_or(|filter| {
                    // A direct k-NN sub-query builds the shared filter inline. Its
                    // filter has no prepared top-k clauses, even when another sub-query
                    // would use that same filter in the prepared Boolean tree.
                    let prepared = !hybrid
                        .queries
                        .iter()
                        .any(|query| crate::hybrid::direct_knn(query).is_some());
                    super::traversal::validate_with_preparation(filter, &cx, prepared).is_ok()
                })
        }
        None => valid(query),
    }
}

pub(super) struct Residency {
    _primary: lucene_store::PrefetchHold,
    _fallback: Option<lucene_store::PrefetchHold>,
}

pub(super) fn hold<S: crate::ShardKind>(
    query: &Query,
    nodes: &[&Knn],
    shard: &SearchShard<S>,
    effort: SearchEffort,
) -> Result<Option<Residency>, Failure> {
    let mapping = shard.meta.mapping();
    if !nodes
        .iter()
        .any(|knn| widened(knn, mapping, effort).is_some())
    {
        return Ok(None);
    }
    // ALLOC: one borrowed field name per reached clause; effort admission
    // charges these before preparation.
    let mut fields = Vec::new();
    super::traversal::warm_fields(query, mapping, |name| fields.push(name));
    fields.sort_unstable();
    fields.dedup();
    let includes = |field: &str| fields.binary_search(&field).is_ok();
    // ALLOC: one slice per vector backing range in the open segments;
    // the search admission accounts for these references and pager holds.
    let mut ranges = Vec::new();
    let segments = shard.reader.segment_readers();
    for segment in segments {
        segment.visit_vector_search_ranges_for(includes, |bytes| ranges.push(bytes));
    }
    let primary = pin(&ranges)?;
    ranges.clear();
    for segment in segments {
        if segment
            .vector_search_needs_fallback(includes)
            .map_err(super::engine)?
        {
            segment.visit_vector_search_ranges(|bytes| ranges.push(bytes));
        }
    }
    let fallback = (!ranges.is_empty()).then(|| pin(&ranges)).transpose()?;
    Ok(Some(Residency {
        _primary: primary,
        _fallback: fallback,
    }))
}

fn pin(ranges: &[&[u8]]) -> Result<lucene_store::PrefetchHold, Failure> {
    lucene_store::prefetch_pinned(ranges).map_err(|error| {
        if matches!(&error, lucene_store::Error::Io(io) if io.kind() == std::io::ErrorKind::WouldBlock) {
            // ALLOC: error path; one message.
            Failure::plain("circuit_breaking_exception", error.to_string())
        } else {
            super::engine(error)
        }
    })
}

/// Extra scratch needed when a query or index effort widens a Lucene query.
/// Prepared graph searches run sequentially. Nested expansion can also retain
/// every child of the selected parents until the entire query is built.
pub(crate) fn reserved<S: crate::ShardKind>(
    query: Option<&Query>,
    shard: &SearchShard<S>,
    effort: SearchEffort,
) -> usize {
    let Some(query) = query else {
        return 0;
    };
    let mut widest = 0;
    let mut expanded = 0usize;
    let mut account = |query: &Query, copies| {
        visit(query, None, &mut |knn, scope| {
            if let Some(width) = widened(knn, shard.meta.mapping(), effort) {
                widest = widest.max(width);
                if knn.expand_nested_docs
                    && scope.is_some()
                    && shard.meta.mapping().nested_parent(&knn.field).is_some()
                {
                    expanded = expanded.saturating_add(copies);
                }
            }
        });
    };
    visit_parts(query, &mut account);
    if widest == 0 {
        return 0;
    }

    let mut field_refs = 0usize;
    visit_parts(query, &mut |part, copies| {
        super::traversal::warm_fields(part, shard.meta.mapping(), |_| {
            field_refs = field_refs.saturating_add(copies);
        });
    });

    // The engine holds both passes' per-leaf hit/ordinal vectors and merged
    // results. Count the full widened collections, including their capacity
    // growth and the per-candidate entries of the diversifying collector.
    let (held, largest) =
        shard
            .reader
            .segment_readers()
            .iter()
            .fold((0usize, 0usize), |(held, largest), segment| {
                let docs = usize::try_from(segment.max_doc).unwrap_or(0);
                (held.saturating_add(widest.min(docs)), largest.max(docs))
            });
    // One leaf searches at a time. Its frontier can retain every vertex
    // (8-byte entries, with spare heap capacity), plus visited bits.
    let mut ranges = 0usize;
    for segment in shard.reader.segment_readers() {
        segment.visit_vector_search_ranges(|_| ranges = ranges.saturating_add(1));
    }
    let scratch = held
        .saturating_mul(256)
        .saturating_add(largest.saturating_mul(32))
        .saturating_add(ranges.saturating_mul(256))
        .saturating_add(field_refs.saturating_mul(32));
    if expanded == 0 {
        return scratch;
    }
    let docs = usize::try_from(shard.reader.max_doc()).unwrap_or(0);
    // Expansion scores each selected parent's live children. Budget one full
    // collection and rewrite at a time, plus the doc and score arrays that
    // remain live for every expanded clause.
    scratch
        .saturating_add(docs.saturating_mul(256))
        .saturating_add(expanded.saturating_mul(docs).saturating_mul(32))
}

fn visit_parts(query: &Query, visit_part: &mut impl FnMut(&Query, usize)) {
    if let Query::More(more) = query
        && let More::Hybrid(hybrid) = more.as_ref()
    {
        for subquery in &hybrid.queries {
            visit_part(subquery, 1);
        }
        if let Some(filter) = &hybrid.filter {
            visit_part(filter, hybrid.queries.len());
        }
    } else {
        visit_part(query, 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsl::parse_chunks;

    #[test]
    fn rescoring_uses_the_stock_first_pass_bounds() {
        for (dimension, width) in [(767, 300), (768, 200), (999, 200), (1000, 100)] {
            assert_eq!(
                first_pass(Some(Rescore::Enabled(None)), dimension, 100),
                width
            );
        }
        assert_eq!(first_pass(Some(Rescore::Enabled(Some(1.5))), 32, 101), 152);
        assert_eq!(first_pass(Some(Rescore::Enabled(Some(1.0))), 32, 1), 100);
        assert_eq!(
            first_pass(Some(Rescore::Enabled(Some(100.0))), 32, 1000),
            MAX_K
        );
        assert_eq!(first_pass(Some(Rescore::Disabled), 32, 1), 1);
        assert_eq!(first_pass(None, 32, 1), 1);
    }

    #[test]
    fn rescore_follows_the_stored_method_and_scroll_policy() {
        let run = |mapping: &str, rescore: &str, effort| {
            let mapping = Mapping::from_json(mapping).expect("mapping");
            let request = format!(
                r#"{{"query":{{"knn":{{"v":{{"vector":[1],"k":100,"rescore":{rescore}}}}}}}}}"#
            );
            let source = parse_chunks([request.as_bytes()]).expect("query");
            let query = source.query.expect("knn");
            let nodes = super::super::nodes(&query);
            let knn = nodes[0];
            let field = lucene_field(knn, &mapping).expect("Lucene field");
            candidates(knn, 100, field, effort)
        };
        let lucene = r#"{"properties":{"v":{"type":"knn_vector","dimension":1,"method":{"name":"hnsw","engine":"lucene","parameters":{"m":4}}}}}"#;
        let legacy = r#"{"properties":{"v":{"type":"knn_vector","dimension":1}}}"#;
        let encoded = lucene.replace(r#""m":4"#, r#""m":4,"encoder":{"name":"sq"}"#);
        let configured = SearchEffort::Configured(Some(160));
        assert_eq!(run(lucene, "true", configured), 300);
        assert_eq!(run(lucene, "{}", configured), 160);
        assert_eq!(run(lucene, r#"{"oversample_factor":2}"#, configured), 200);
        assert_eq!(run(lucene, "false", configured), 160);
        assert_eq!(run(lucene, "true", SearchEffort::Legacy), 100);
        assert_eq!(run(legacy, "true", configured), 160);
        assert_eq!(run(&encoded, "true", configured), 160);
    }
}
