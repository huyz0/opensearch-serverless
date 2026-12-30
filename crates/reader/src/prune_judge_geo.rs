//! Geo clauses of the pruning judge: a `geo_bounding_box` or `geo_distance`
//! filter on a `geo_point` field whose box the commit's digest holds.
//!
//! Both lower to a document query the engine builds (`Extended(Document)`),
//! reached by downcasting the dereferenced query. A bounding box is a
//! two-dimension point range, or across the dateline a boolean of two; a
//! distance query filters on the box `Rectangle::from_point_distance` gives,
//! encoded as its own weight encodes it, before its distance test, so no
//! match lies outside that box. A query the shapes below do not name may
//! match.

use lucene_search::document::DocumentQuery;
use lucene_search::document::geo::{ConstantScoreBoolean, LatLonPointDistanceQuery};
use lucene_search::extended_query::{DocumentClause, PointRangeQuery};
use lucene_util::geo::{GeoEncodingUtils, Rectangle};
use oss_format::PruningDigest;

/// Whether no point of the commit can match the document clause.
pub(crate) fn document_excludes(clause: &DocumentClause, digest: &PruningDigest) -> bool {
    if clause.filter.is_some() || clause.fallback.is_some() {
        return false;
    }
    query_excludes(&*clause.query, digest)
}

fn query_excludes(query: &dyn DocumentQuery, digest: &PruningDigest) -> bool {
    let any = query.as_any_query();
    if let Some(range) = any.downcast_ref::<PointRangeQuery>() {
        return range_excludes(range, digest);
    }
    if let Some(distance) = any.downcast_ref::<LatLonPointDistanceQuery>() {
        return distance_excludes(distance, digest);
    }
    if let Some(all) = any.downcast_ref::<ConstantScoreBoolean>() {
        let mut clauses = all.clauses.iter().map(|c| query_excludes(&**c, digest));
        return if all.must {
            clauses.any(|excluded| excluded)
        } else {
            // A boolean of no clause matches nothing, but is left to the search.
            !all.clauses.is_empty() && clauses.all(|excluded| excluded)
        };
    }
    false
}

/// A box of two four-byte dimensions (latitude, longitude) against the
/// field's box.
fn range_excludes(range: &PointRangeQuery, digest: &PruningDigest) -> bool {
    if range.num_dims != 2 || range.bytes_per_dim != 4 {
        return false;
    }
    let (Some(lat), Some(lon)) = (
        pair(&range.lower, &range.upper, 0),
        pair(&range.lower, &range.upper, 4),
    ) else {
        return false;
    };
    digest
        .bounds()
        .geo_bound(&range.field)
        .is_some_and(|g| misses(lat, g.range.lat) || misses(lon, g.range.lon))
}

/// The distance query's own filter box, as its weight computes it.
fn distance_excludes(query: &LatLonPointDistanceQuery, digest: &PruningDigest) -> bool {
    let Some(held) = digest.bounds().geo_bound(query.field()) else {
        return false;
    };
    let Some((lat, lons)) = distance_box(query) else {
        return false;
    };
    misses(lat, held.range.lat) || lons.iter().all(|lon| misses(*lon, held.range.lon))
}

/// An inclusive range of encoded ints.
type Span = (i32, i32);

/// Encoded latitude range and the two longitude ranges of the query's box.
fn distance_box(q: &LatLonPointDistanceQuery) -> Option<(Span, [Span; 2])> {
    let b = Rectangle::from_point_distance(q.latitude(), q.longitude(), q.radius_meters()).ok()?;
    let lat = (
        GeoEncodingUtils::encode_latitude(b.min_lat).ok()?,
        GeoEncodingUtils::encode_latitude(b.max_lat).ok()?,
    );
    let (lo, hi, lo2) = if b.crosses_dateline() {
        (
            i32::MIN,
            GeoEncodingUtils::encode_longitude(b.max_lon).ok()?,
            GeoEncodingUtils::encode_longitude(b.min_lon).ok()?,
        )
    } else {
        (
            GeoEncodingUtils::encode_longitude(b.min_lon).ok()?,
            GeoEncodingUtils::encode_longitude(b.max_lon).ok()?,
            i32::MAX,
        )
    };
    Some((lat, [(lo, hi), (lo2, i32::MAX)]))
}

/// Whether `[a.0, a.1]` and `[b.0, b.1]` share no value.
fn misses(a: (i32, i32), b: (i32, i32)) -> bool {
    a.1 < b.0 || a.0 > b.1
}

/// The sortable ints at `at` of the lower and upper corners.
fn pair(lower: &[u8], upper: &[u8], at: usize) -> Option<(i32, i32)> {
    let int = |bytes: &[u8]| -> Option<i32> {
        let end = at.checked_add(4)?;
        let four: [u8; 4] = bytes.get(at..end)?.try_into().ok()?;
        Some(i32::from_be_bytes(four) ^ i32::MIN)
    };
    Some((int(lower)?, int(upper)?))
}

#[cfg(test)]
#[path = "prune_judge_geo_tests.rs"]
mod tests;
