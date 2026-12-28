//! The shard-level result of a `geohash_grid`, `geotile_grid` or `geohex_grid`
//! (`InternalGeoGrid` at OpenSearch 3.10.0), its reduce across shards
//! (`InternalGeoGrid.reduce`) and its response body
//! (`InternalGeoGrid.doXContentBody`).

use std::io::{self, Write};

use crate::aggs::bucket::geo_cell::GridKind;
use crate::aggs::bucket::running;
use crate::aggs::bucket::sub_values::{BucketSubs, reduce_keyed, write_subs};
use crate::aggs::partial::Value;

/// The box a grid's `bounds` keeps points in (`GeoBoundingBox`): a point
/// counts when its latitude is within the top and bottom and its longitude
/// within the left and right, across the date line when left is right of
/// right.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    /// The top latitude.
    pub top: f64,
    /// The left longitude.
    pub left: f64,
    /// The bottom latitude.
    pub bottom: f64,
    /// The right longitude.
    pub right: f64,
}

impl Bounds {
    /// Whether the point `(lat, lon)` lies in the box.
    pub fn contains(&self, lat: f64, lon: f64) -> bool {
        if lat > self.top || lat < self.bottom {
            return false;
        }
        if self.left <= self.right {
            lon >= self.left && lon <= self.right
        } else {
            lon >= self.left || lon <= self.right
        }
    }
}

/// What a grid aggregation asks for.
#[derive(Clone, Debug, PartialEq)]
pub struct GeoGridSpec {
    /// Which grid.
    pub kind: GridKind,
    /// The cells' precision.
    pub precision: u8,
    /// How many buckets the answer keeps.
    pub size: usize,
    /// How many a shard keeps.
    pub shard_size: usize,
    /// `bounds`; `None` when none was given or one of its corners is missing
    /// (`GeoBoundingBox.isUnbounded`).
    pub bounds: Option<Bounds>,
    /// `missing`: the point `(lat, lon)` a document with none reads.
    pub missing: Option<(f64, f64)>,
}

impl GeoGridSpec {
    /// A grid of `kind` with every option at its default: `size` 10000 and
    /// a shard size of the same (`GeoGridAggregationBuilder`'s defaults), no
    /// bounds.
    pub fn new(kind: GridKind) -> Self {
        Self {
            kind,
            precision: kind.default_precision(),
            size: DEFAULT_SIZE,
            shard_size: DEFAULT_SIZE,
            bounds: None,
            missing: None,
        }
    }
}

/// `GeoGridAggregationBuilder.DEFAULT_MAX_NUM_CELLS`.
pub const DEFAULT_SIZE: usize = 10_000;

/// What one shard (or one reduce) holds for a grid.
#[derive(Clone, Debug, PartialEq)]
pub struct GeoGridResult {
    /// What the aggregation asked for.
    pub spec: GeoGridSpec,
    /// `(cell, document count)`, in answer order: the most documents first,
    /// ties by the larger cell.
    pub buckets: Vec<(i64, u64)>,
    /// The buckets' sub-aggregations, one list a bucket.
    pub subs: BucketSubs,
}

impl GeoGridResult {
    /// A result with no bucket.
    pub fn empty(spec: &GeoGridSpec) -> Self {
        Self {
            // ALLOC: one spec a grid, bounded by the request's.
            spec: spec.clone(),
            // ALLOC: empty.
            buckets: Vec::new(),
            subs: BucketSubs::default(),
        }
    }
}

/// Puts `buckets` (with their `subs` lists, one a bucket) in answer order and
/// keeps the first `keep` (`BucketPriorityQueue`).
pub fn order_and_keep(buckets: &mut Vec<(i64, u64)>, subs: &mut BucketSubs, keep: usize) {
    // ALLOC: one index a bucket, bounded by the buckets merged.
    let mut at: Vec<usize> = (0..buckets.len()).collect();
    at.sort_by(|&a, &b| {
        let (x, y) = (buckets[a], buckets[b]);
        y.1.cmp(&x.1).then_with(|| y.0.cmp(&x.0))
    });
    at.truncate(keep);
    // ALLOC: one entry a kept bucket, bounded by the shard size.
    let kept: Vec<(i64, u64)> = at.iter().filter_map(|&i| buckets.get(i).copied()).collect();
    if !subs.lists.is_empty() {
        let lists = std::mem::take(&mut subs.lists);
        // ALLOC: one list a kept bucket, bounded by the shard size.
        subs.lists = at.iter().filter_map(|&i| lists.get(i).cloned()).collect();
    }
    *buckets = kept;
}

/// `InternalGeoGrid.reduce` as a final reduce: `None` unless there is a part,
/// every part is a grid, and the answer is within the bucket limit.
pub fn reduce(parts: &[Value]) -> Option<Value> {
    // ALLOC: one reference a shard, bounded by the shards that answered.
    let results: Option<Vec<&GeoGridResult>> = parts
        .iter()
        .map(|p| match p {
            Value::GeoGrid(r) => Some(r.as_ref()),
            _ => None,
        })
        // ALLOC: one reference a shard, as above.
        .collect();
    let results = results?;
    if results.is_empty() {
        return None;
    }
    let reduced = reduce_results(&results);
    if !running::add(reduced.buckets.len()) {
        return None;
    }
    // ALLOC: one box a grid, bounded by the request's.
    Some(Value::GeoGrid(Box::new(reduced)))
}

/// The final reduce of `parts`, which are not empty: counts added over the
/// shards, the best `size` kept.
pub fn reduce_results(parts: &[&GeoGridResult]) -> GeoGridResult {
    let spec = parts
        .first()
        .map(|p| p.spec.clone())
        .unwrap_or_else(|| GeoGridSpec::new(GridKind::Geohash));
    // ALLOC: one entry a cell of the shards' buckets, summed in place below.
    let mut buckets: Vec<(i64, u64)> =
        Vec::with_capacity(parts.iter().map(|p| p.buckets.len()).sum());
    for part in parts {
        buckets.extend_from_slice(&part.buckets);
    }
    buckets.sort_unstable_by_key(|b| b.0);
    buckets.dedup_by(|later, earlier| {
        let same = later.0 == earlier.0;
        if same {
            earlier.1 = earlier.1.saturating_add(later.1);
        }
        same
    });
    // ALLOC: one list a shard, bounded by the shards that answered.
    let keyed: Vec<(Vec<i64>, &BucketSubs)> = parts
        .iter()
        // ALLOC: one key a bucket a shard, as above.
        .map(|p| (p.buckets.iter().map(|b| b.0).collect(), &p.subs))
        // ALLOC: as above.
        .collect();
    // ALLOC: one reference a shard, as above.
    let refs: Vec<(&[i64], &BucketSubs)> = keyed.iter().map(|(k, s)| (k.as_slice(), *s)).collect();
    // ALLOC: one key a bucket, as above.
    let order: Vec<i64> = buckets.iter().map(|b| b.0).collect();
    let mut subs = reduce_keyed(&refs, &order);
    order_and_keep(&mut buckets, &mut subs, spec.size);
    GeoGridResult {
        spec,
        buckets,
        subs,
    }
}

/// Writes the body of the reduce of the one shard result `result`: its
/// buckets, each keyed by its cell's text.
pub fn write_geo_grid(out: &mut dyn Write, result: &GeoGridResult) -> io::Result<()> {
    let reduced = reduce_results(&[result]);
    out.write_all(b"\"buckets\":[")?;
    for (i, (cell, count)) in reduced.buckets.iter().enumerate() {
        if i > 0 {
            out.write_all(b",")?;
        }
        out.write_all(b"{\"key\":")?;
        oss_rest::write_json_str(out, &reduced.spec.kind.key_text(*cell))?;
        write!(out, ",\"doc_count\":{count}")?;
        write_subs(out, &reduced.subs.meta, reduced.subs.lists.get(i))?;
        out.write_all(b"}")?;
    }
    out.write_all(b"]")
}
