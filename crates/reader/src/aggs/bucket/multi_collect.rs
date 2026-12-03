//! Running a `multi_terms` on one shard: the engine's `composite` node counts
//! every combination of the terms' values (`composite_collect`), and the
//! shard keeps the best `shard_size` of them by the order, as
//! `MultiTermsAggregator` does.

use lucene_aggs::bucket_aggs::AggResult;
use lucene_search::global_ords::keyword_column;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::bucket::BUCKET_LIMIT;
use crate::aggs::bucket::composite::{CompositeSpec, KeyPart, SourceKind};
use crate::aggs::bucket::composite_collect;
use crate::aggs::bucket::multi::{MultiKey, MultiPart, MultiResult};
use crate::aggs::bucket::terms::TermsSpec;
use crate::aggs::bucket::terms_collect::too_many_buckets;
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::Value;
use crate::failure::Failure;
use crate::mapping::FieldType;
use crate::search::ShardError;

/// The most distinct values `field` holds on `shard`, from its doc values'
/// metadata: each segment's terms or values, summed. A field this cannot
/// count is the bucket limit's worth.
fn field_values<S: BlobStore + 'static>(shard: &OpenShard<S>, field: &str) -> usize {
    let mut total = 0usize;
    for segment in shard.reader.segment_readers() {
        let Some(info) = segment
            .field_infos()
            .fields
            .iter()
            .find(|i| i.name == field)
        else {
            continue;
        };
        if let Ok(Some((_, _, entry))) = keyword_column(segment, field) {
            total =
                total.saturating_add(usize::try_from(entry.terms_dict_size).unwrap_or(usize::MAX));
            continue;
        }
        let Some((meta, _)) = segment.doc_values_for_field(info.number) else {
            // A field indexed without doc values gives no key.
            continue;
        };
        let values = meta
            .sorted_numeric_entry(info.number)
            .map(|e| e.numeric.num_values)
            .or_else(|| meta.numeric_entry(info.number).map(|e| e.num_values));
        let Some(values) = values else {
            return BUCKET_LIMIT.saturating_add(1);
        };
        total = total.saturating_add(usize::try_from(values).unwrap_or(usize::MAX));
    }
    total
}

/// The most combinations a `multi_terms` over `spec`'s fields keeps on
/// `shard`: no more than the product of each field's distinct values, and
/// no more than the bucket limit and the one past it that tells the shard
/// it overflowed.
pub fn combinations<S: BlobStore + 'static>(shard: &OpenShard<S>, spec: &CompositeSpec) -> usize {
    spec.sources
        .iter()
        .fold(1usize, |product, source| {
            product.saturating_mul(field_values(shard, &source.field))
        })
        .min(spec.size)
}

fn spec_of(agg: &MetricAgg) -> TermsSpec {
    agg.terms.as_deref().cloned().unwrap_or_default()
}

fn engine_error(reason: &str) -> ShardError {
    ShardError {
        status: 500,
        // ALLOC: error path; one message.
        failure: Failure::opensearch("exception", reason.to_owned()),
    }
}

/// The refusal of a source the node does not serve yet over a date field:
/// any term of a `multi_terms`, whose key the response writes as text in
/// the field's format, and a `composite`'s `histogram` source, whose key is
/// the formatted double. A `composite`'s `terms` and `date_histogram`
/// sources key a date by its milliseconds, as a long field's.
pub fn check<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
) -> Result<(), ShardError> {
    let Some(composite) = agg.composite.as_deref() else {
        return Ok(());
    };
    let multi = agg.metric == Metric::MultiTerms;
    for source in &composite.sources {
        let date = shard
            .meta
            .mapping
            .get(&source.field)
            .is_some_and(|f| f.ty == FieldType::Date);
        if !date {
            continue;
        }
        let reason = if multi {
            // ALLOC: error path; one message.
            format!(
                "aggregating date [{}] is not supported by this node yet",
                source.field
            )
        } else if matches!(source.kind, SourceKind::Histogram { .. }) {
            // ALLOC: error path; one message.
            format!(
                "a [histogram] source over the date field [{}] is not supported by this node yet",
                source.field
            )
        } else {
            continue;
        };
        return Err(ShardError {
            status: 400,
            failure: Failure::plain("illegal_argument_exception", reason),
        });
    }
    Ok(())
}

/// The result of no bucket: a term on an unmapped field, or no match.
pub fn empty(agg: &MetricAgg) -> Value {
    // ALLOC: one box a `multi_terms`, bounded by the request's.
    Value::Multi(Box::new(MultiResult::of_shard(&spec_of(agg), Vec::new())))
}

/// The shard-level result of `agg` from the engine's `composite` `result`.
pub fn value<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
) -> Result<Value, ShardError> {
    let Value::Composite(composite) = composite_collect::value_from(agg, shard, result)? else {
        return Err(engine_error("an aggregation result of another kind"));
    };
    if composite.buckets.len() > BUCKET_LIMIT {
        return Err(too_many_buckets(composite.buckets.len(), BUCKET_LIMIT));
    }
    // ALLOC: one entry a combination of the terms' values, at most the bucket limit.
    let mut counted = Vec::with_capacity(composite.buckets.len());
    for (parts, count) in composite.buckets {
        // ALLOC: one key a combination, as above.
        let key: Result<MultiKey, ShardError> = parts
            .into_iter()
            .map(|part| match part {
                KeyPart::Term(term) => {
                    // ALLOC: one term a part of a key, as above.
                    Ok(MultiPart::Text(String::from_utf8_lossy(&term).into_owned()))
                }
                KeyPart::Long(n) => Ok(MultiPart::Long(n)),
                KeyPart::Double(d) => Ok(MultiPart::Double(super::terms_collect::key_of_double(d))),
                KeyPart::Missing => Err(engine_error("a multi_terms key of another kind")),
            })
            // ALLOC: as above.
            .collect();
        counted.push((key?, count));
    }
    // ALLOC: one box a `multi_terms`, bounded by the request's.
    Ok(Value::Multi(Box::new(MultiResult::of_shard(
        &spec_of(agg),
        counted,
    ))))
}
