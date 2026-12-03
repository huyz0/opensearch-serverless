//! Running a grid aggregation on one shard: the engine's numeric
//! `SignificantTerms` node with a cell key (`GeoGridAggregator`), which counts
//! each document once for each cell its points fall in, and its result as
//! `InternalGeoGrid` holds it.

use std::sync::Arc;

use lucene_aggs::bucket_aggs::{AggNode, AggResult, CellKey, SignificantKey};
use lucene_aggs::geo_aggs::decode_point;
use lucene_util::geo::GeoEncodingUtils;
use oss_blob::BlobStore;

use crate::OpenShard;
use crate::aggs::bucket::geo_cell::GridKind;
use crate::aggs::bucket::geo_grid::{Bounds, GeoGridResult, GeoGridSpec, order_and_keep};
use crate::aggs::bucket::keyword_subs;
use crate::aggs::bucket::sub_values::BucketSubs;
use crate::aggs::metric::{Metric, MetricAgg};
use crate::aggs::partial::Value;
use crate::failure::Failure;
use crate::search::ShardError;

/// The kind of grid `metric` is, if it is one.
pub fn kind_of(metric: Metric) -> Option<GridKind> {
    match metric {
        Metric::GeohashGrid => Some(GridKind::Geohash),
        Metric::GeotileGrid => Some(GridKind::Tile),
        Metric::GeohexGrid => Some(GridKind::Hex),
        _ => None,
    }
}

/// The spec of `agg`, which is a grid.
pub fn spec_of(agg: &MetricAgg) -> GeoGridSpec {
    agg.geo_grid
        .as_deref()
        .cloned()
        .unwrap_or_else(|| GeoGridSpec::new(kind_of(agg.metric).unwrap_or(GridKind::Geohash)))
}

fn engine_error(reason: &str) -> ShardError {
    ShardError {
        status: 500,
        // ALLOC: error path; one message.
        failure: Failure::opensearch("exception", reason.to_owned()),
    }
}

/// The result of a field this shard does not map: no cell at all.
pub fn unmapped(spec: &GeoGridSpec) -> Value {
    // ALLOC: one box a grid, bounded by the request's.
    Value::GeoGrid(Box::new(GeoGridResult::empty(spec)))
}

/// What the engine asks of a point: the cell it falls in, if the grid's
/// bounds keep it.
#[derive(Debug)]
struct Cells {
    kind: GridKind,
    precision: u8,
    bounds: Option<Bounds>,
}

impl CellKey for Cells {
    fn key(&self, packed: i64) -> Option<i64> {
        let (lat, lon) = decode_point(packed);
        if self.bounds.is_some_and(|b| !b.contains(lat, lon)) {
            return None;
        }
        Some(self.kind.encode(lat, lon, self.precision))
    }
}

/// The packed value of a point, as `LatLonDocValuesField` stores it.
fn packed((lat, lon): (f64, f64)) -> Option<i64> {
    let lat = GeoEncodingUtils::encode_latitude(lat).ok()?;
    let lon = GeoEncodingUtils::encode_longitude(lon).ok()?;
    Some((i64::from(lat) << 32) | (i64::from(lon) & 0xFFFF_FFFF))
}

/// The engine's node for the grid `agg`, its sub-aggregations not yet under
/// it.
pub fn node(agg: &MetricAgg) -> AggNode {
    let spec = spec_of(agg);
    AggNode::SignificantTerms {
        // ALLOC: one field name an aggregation, bounded by the request's.
        field: agg.field.clone(),
        numeric: true,
        terms: false,
        missing_term: None,
        missing: spec.missing.and_then(packed),
        text: None,
        // ALLOC: one key function a grid, bounded by the request's.
        cells: Some(Arc::new(Cells {
            kind: spec.kind,
            precision: spec.precision,
            bounds: spec.bounds,
        })),
        // ALLOC: empty; `keyed_subs` adds the sub-aggregations.
        subs: Vec::new(),
    }
}

/// The shard-level result of the grid `agg` from the engine's `result` (none
/// for an unmapped field), with every bucket's sub-aggregation values: the
/// best `shard_size` buckets.
pub fn value<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
) -> Result<Value, ShardError> {
    let spec = spec_of(agg);
    let (keys, subs) = match result {
        Some(AggResult::Significant { buckets, subs }) => (
            buckets.into_iter().next().map(|b| b.1).unwrap_or_default(),
            subs,
        ),
        // ALLOC: empty.
        None => (Vec::new(), Vec::new()),
        Some(AggResult::Refused(why)) => return Err(engine_error(&why)),
        Some(_) => return Err(engine_error("an aggregation result of another kind")),
    };
    // ALLOC: one entry a cell, at most the bucket limit (the engine counts
    // every key against it).
    let mut buckets: Vec<(i64, u64)> = Vec::with_capacity(keys.len());
    for (key, count) in &keys {
        let SignificantKey::Long(cell) = key else {
            return Err(engine_error("a grid key that is not a number"));
        };
        buckets.push((*cell, *count));
    }
    let mut bucket_subs = BucketSubs::default();
    if !agg.subs.is_empty() {
        let (meta, lists) = keyword_subs::sub_values(agg, shard, subs, buckets.len(), false)?;
        bucket_subs = BucketSubs {
            meta,
            empty: keyword_subs::empty_values(agg, shard)?,
            lists,
        };
    }
    order_and_keep(&mut buckets, &mut bucket_subs, spec.shard_size);
    // ALLOC: one box a grid, bounded by the request's.
    Ok(Value::GeoGrid(Box::new(GeoGridResult {
        spec,
        buckets,
        subs: bucket_subs,
    })))
}

/// The engine's node for the grid `agg` under a single-bucket aggregation,
/// with its own sub-aggregations under it.
pub fn sub_node<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    ords: &mut std::collections::HashMap<String, Arc<lucene_search::global_ords::GlobalOrds>>,
    queries: &mut crate::aggs::bucket::filters_collect::Queries<'_>,
) -> Result<AggNode, ShardError> {
    let mut made = node(agg);
    crate::aggs::bucket::with_subs::attach(&mut made, agg, shard, ords, queries)?;
    Ok(made)
}

/// The grid `agg`'s value under its one owning bucket, from the engine's
/// `result`; a parent of several buckets is refused, as the parser refuses it.
pub fn owned<S: BlobStore + 'static>(
    agg: &MetricAgg,
    shard: &OpenShard<S>,
    result: Option<AggResult>,
    owners: usize,
) -> Result<Vec<Value>, ShardError> {
    if owners != 1 {
        return Err(engine_error(
            "a grid under a bucket aggregation of several buckets",
        ));
    }
    // ALLOC: one grid under its one owning bucket.
    Ok(vec![value(agg, shard, result)?])
}
