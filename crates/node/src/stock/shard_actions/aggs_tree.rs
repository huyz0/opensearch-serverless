//! A shard-level result read back as stock, held against its request at
//! every depth: the forwarded answer writes whatever results the reader
//! gives, so each result, and each bucket's sub-aggregations, must carry the
//! name and the writeable a Java shard answers the request with.

use oss_stock_wire::aggs::{AggResult, InternalAggregation, InternalAggregations, Terms};
use oss_transport::actions::search_shard::aggs::{AggKind, AggRequest};
use oss_transport::exception::RemoteException;

use super::aggs::wrong;
use super::refuse;

/// Whether a Java shard answers `kind` with the writeable `name`.
fn writes(kind: AggKind, name: &str) -> bool {
    match kind {
        AggKind::Terms => matches!(name, "sterms" | "lterms" | "dterms"),
        AggKind::Percentiles => name == "tdigest_percentiles",
        AggKind::PercentileRanks => name == "tdigest_percentile_ranks",
        other => name == other.name(),
    }
}

/// Calls `f` with each bucket's sub-aggregations, and a histogram's
/// empty-bucket ones, for the bucket results the forwarded answer writes; a
/// result without buckets calls it never.
fn each_bucket(
    result: &mut AggResult,
    f: &mut dyn FnMut(&mut InternalAggregations) -> Result<(), RemoteException>,
) -> Result<(), RemoteException> {
    match result {
        AggResult::Terms(Terms::String(t)) => t
            .buckets
            .iter_mut()
            .try_for_each(|b| f(&mut b.aggregations)),
        AggResult::Terms(Terms::Long(t)) => t
            .buckets
            .iter_mut()
            .try_for_each(|b| f(&mut b.aggregations)),
        AggResult::Terms(Terms::Double(t)) => t
            .buckets
            .iter_mut()
            .try_for_each(|b| f(&mut b.aggregations)),
        AggResult::DateHistogram(h) => {
            if let Some(e) = h.empty_buckets.as_mut() {
                f(&mut e.aggregations)?;
            }
            h.buckets
                .iter_mut()
                .try_for_each(|b| f(&mut b.aggregations))
        }
        AggResult::Histogram(h) => {
            if let Some(e) = h.empty_buckets.as_mut() {
                f(&mut e.aggregations)?;
            }
            h.buckets
                .iter_mut()
                .try_for_each(|b| f(&mut b.aggregations))
        }
        AggResult::Range(r) | AggResult::DateRange(r) | AggResult::GeoDistance(r) => r
            .buckets
            .iter_mut()
            .try_for_each(|b| f(&mut b.aggregations)),
        _ => Ok(()),
    }
}

/// An empty `terms` as `UnmappedTerms`, which a Java shard answers for a
/// field its index does not map: the coordinator skips it when reducing,
/// where an empty result of another key type than the other shards'
/// fails the search. The reader answers an unmapped field with an empty
/// `lterms`, and an empty result reduces the same either way.
fn unmap_empty(result: &mut AggResult) {
    let header = match result {
        AggResult::Terms(Terms::String(t)) if t.buckets.is_empty() && t.other_doc_count == 0 => {
            t.header.clone()
        }
        AggResult::Terms(Terms::Long(t)) if t.buckets.is_empty() && t.other_doc_count == 0 => {
            t.header.clone()
        }
        AggResult::Terms(Terms::Double(t)) if t.buckets.is_empty() && t.other_doc_count == 0 => {
            t.header.clone()
        }
        _ => return,
    };
    *result = AggResult::Terms(Terms::Unmapped(header));
}

/// Holds `got` against `asked`, then writes its empty `terms` as unmapped.
///
/// # Errors
///
/// An `IllegalStateException` naming the aggregation whose result, or any
/// of whose buckets' sub-aggregations, is not what `asked` asks for.
pub(super) fn hold(
    asked: &AggRequest,
    got: &mut InternalAggregation,
) -> Result<(), RemoteException> {
    if got.name != asked.name || !writes(asked.kind, got.result.writeable_name()) {
        return Err(wrong(asked));
    }
    each_bucket(&mut got.result, &mut |subs| {
        if subs.aggregations.len() != asked.subs.len() {
            return Err(wrong(asked));
        }
        asked
            .subs
            .iter()
            .zip(subs.aggregations.iter_mut())
            .try_for_each(|(a, g)| hold(a, g))
    })?;
    unmap_empty(&mut got.result);
    Ok(())
}

/// Refuses, before the engines are asked, every aggregation at any depth
/// whose stock result this node cannot write yet.
///
/// # Errors
///
/// An `IllegalArgumentException` naming the first such aggregation.
pub(super) fn check(asked: &[AggRequest]) -> Result<(), RemoteException> {
    for a in asked {
        if matches!(a.kind, AggKind::RareTerms | AggKind::MultiTerms) {
            // ALLOC: one message per refused request.
            return Err(refuse::unsupported(format!(
                "the {} aggregation [{}] is not supported on a shard this node holds yet",
                a.kind.name(),
                a.name
            )));
        }
        check(&a.subs)?;
    }
    Ok(())
}
