//! A sorted search's keys and values as a stock 3.10.0 shard answers its
//! coordinator with them: each key reduced to the plain `SortField`
//! `Lucene.writeSortField` writes, its `DocValueFormat`, and each hit's
//! values typed as the key's comparator holds them (`Integer` for an int
//! key, `BytesRef` for a keyword or `ip`, `Float` for a score).

use oss_reader::search::{SortValue as Engine, SortValues};
use oss_reader::search_sort_shape::{KeyFormat, KeyShape, MergeMissing, MergeType};
use oss_stock_wire::search::{MissingValue, SortField, SortValue};
use oss_stock_wire::{DocValueFormat, GenericValue};
use oss_transport::exception::RemoteException;

use super::super::shard_actions::{Sorted, refuse};

fn format(format: KeyFormat) -> DocValueFormat {
    match format {
        KeyFormat::Raw => DocValueFormat::Raw,
        KeyFormat::Boolean => DocValueFormat::Boolean,
        KeyFormat::Ip => DocValueFormat::Ip,
        KeyFormat::Date => super::super::shard_actions::aggs::default_date(),
    }
}

fn field(shape: &KeyShape) -> SortField {
    let missing = match shape.missing {
        MergeMissing::None => MissingValue::Value(GenericValue::Null),
        MergeMissing::Int(v) => MissingValue::Value(GenericValue::Int(v)),
        MergeMissing::Long(v) => MissingValue::Value(GenericValue::Long(v)),
        MergeMissing::Float(v) => MissingValue::Value(GenericValue::Float(v)),
        MergeMissing::Double(v) => MissingValue::Value(GenericValue::Double(v)),
        MergeMissing::StringFirst => MissingValue::StringFirst,
        MergeMissing::StringLast => MissingValue::StringLast,
    };
    SortField {
        // ALLOC: one name a sort key.
        field: shape.field.clone(),
        sort_type: shape.ty.ordinal(),
        missing,
        reverse: shape.reverse,
    }
}

fn wrong(shape: &KeyShape, value: &Engine) -> RemoteException {
    // ALLOC: one message per failed query phase.
    refuse::illegal_state(format!(
        "the reader answered the sort value {value:?} for a key of type {:?}",
        shape.ty
    ))
}

/// One value as the key's comparator holds it; a term moves.
fn value(shape: &KeyShape, value: Engine) -> Result<SortValue, RemoteException> {
    Ok(match (shape.ty, value) {
        (MergeType::Score, Engine::Score(v)) | (MergeType::Float, Engine::Float(v)) => {
            SortValue::Float(v)
        }
        // A `boolean` key reads its doc values as longs: a document without
        // one holds the long edge that stands for the int one.
        (MergeType::Int, Engine::Long(i64::MAX)) => SortValue::Int(i32::MAX),
        (MergeType::Int, Engine::Long(i64::MIN)) => SortValue::Int(i32::MIN),
        (MergeType::Doc | MergeType::Int, Engine::Long(v)) => match i32::try_from(v) {
            Ok(v) => SortValue::Int(v),
            Err(_) => return Err(wrong(shape, &Engine::Long(v))),
        },
        (MergeType::Long, Engine::Long(v)) => SortValue::Long(v),
        (MergeType::Double, Engine::Double(v)) => SortValue::Double(v),
        (MergeType::String, Engine::Term(Some(v)) | Engine::Ip(Some(v))) => SortValue::Bytes(v),
        (MergeType::String, Engine::Term(None) | Engine::Ip(None)) => SortValue::Null,
        (_, other) => return Err(wrong(shape, &other)),
    })
}

/// The bytes a hit's typed values hold, beyond the list that holds them.
pub(super) fn value_bytes(values: &[SortValue]) -> usize {
    values.iter().fold(0usize, |n, v| {
        let own = match v {
            SortValue::Bytes(b) => b.len(),
            SortValue::String(s) | SortValue::BigInteger(s) => s.len(),
            _ => 0,
        };
        n.saturating_add(own)
            .saturating_add(std::mem::size_of::<SortValue>())
    })
}

/// The keys `shapes` and each hit's `values`, moved, as the query phase
/// answers them.
///
/// # Errors
///
/// A hit with another count of values than keys, or a value of another
/// type than its key's, as an `IllegalStateException`.
pub(super) fn sorted(
    shapes: &[KeyShape],
    values: Vec<SortValues>,
) -> Result<Sorted, RemoteException> {
    // ALLOC: one list a hit, at most the window.
    let mut typed = Vec::with_capacity(values.len());
    for hit in values {
        if hit.len() != shapes.len() {
            // ALLOC: one message per failed query phase.
            return Err(refuse::illegal_state(format!(
                "the reader answered {} sort values for {} keys",
                hit.len(),
                shapes.len()
            )));
        }
        typed.push(
            shapes
                .iter()
                .zip(hit)
                .map(|(shape, v)| value(shape, v))
                .collect::<Result<Vec<_>, _>>()?,
        );
    }
    Ok(Sorted {
        // ALLOC: one field and one format a key, at most MAX_SORT_KEYS.
        fields: shapes.iter().map(field).collect(),
        formats: shapes.iter().map(|s| format(s.format)).collect(),
        values: typed,
    })
}

/// A sorted top's best score, as `SimpleTopDocsCollectorContext` takes it:
/// the first hit's first key when the sort starts by descending score, else
/// none.
pub(super) fn max_score(sorted: &Sorted) -> Option<f32> {
    let by_score = sorted
        .fields
        .first()
        .is_some_and(|f| f.sort_type == MergeType::Score.ordinal() && !f.reverse);
    if !by_score {
        return None;
    }
    match sorted.values.first().and_then(|v| v.first()) {
        Some(SortValue::Float(score)) => Some(*score),
        _ => None,
    }
}

#[cfg(test)]
#[path = "search_sort_tests.rs"]
mod tests;
