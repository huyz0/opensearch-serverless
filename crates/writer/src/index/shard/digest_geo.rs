//! The boxes of a commit's `geo_point` fields, for the pruning digest.
//!
//! Each segment's BKD root bounds (`.kdm`, parsed when the segment opens)
//! hold the smallest and largest encoded latitude and longitude of its
//! points: eight bytes each, latitude first. The commit's box is the union
//! over segments, deleted documents included. A segment whose points of the
//! field cannot be read as two four-byte dimensions spoils the field for the
//! whole commit: a box from the other segments alone would be too narrow.

use lucene_search::directory_reader::SegmentReader;
use oss_format::{GeoBound, GeoRange};

use crate::mapping::Mapping;

/// One field's box while the segments are folded in.
struct Folding {
    name: String,
    range: Option<GeoRange>,
    spoiled: bool,
}

/// The `geo_point` boxes of `segments` under `mapping`.
///
/// # Errors
///
/// A segment's points that do not decode.
pub(super) fn geo_bounds(
    mapping: &Mapping,
    segments: &[SegmentReader],
) -> Result<Vec<GeoBound>, String> {
    let mut mapped: Vec<String> = mapping
        .leaves()
        .into_iter()
        .filter(|(_, leaf)| leaf.ty().name() == "geo_point")
        .map(|(name, _)| name)
        // ALLOC: one name a geo_point leaf, at most the mapping's field limit.
        .collect();
    if mapped.is_empty() {
        return Ok(Vec::new());
    }
    mapped.sort();
    // ALLOC: one entry a geo field with points, at most the mapping's field limit.
    let mut folding: Vec<Folding> = mapped
        .into_iter()
        .map(|name| Folding {
            name,
            range: None,
            spoiled: false,
        })
        // ALLOC: one entry a geo_point leaf, at most the mapping's field limit.
        .collect();
    for segment in segments {
        // ALLOC: error path; one message.
        let points = segment.points_reader().map_err(|e| e.to_string())?;
        for info in &segment.field_infos().fields {
            let Ok(at) = folding.binary_search_by(|f| f.name.as_str().cmp(&info.name)) else {
                continue;
            };
            let Some(entry) = folding.get_mut(at) else {
                continue;
            };
            if info.point_dimension_count == 0 {
                continue;
            }
            let found = points.field(info.number).and_then(range_of);
            match (found, entry.range) {
                (None, _) => {
                    entry.spoiled = true;
                    entry.range = None;
                }
                (Some(found), Some(so_far)) => entry.range = Some(so_far.union(found)),
                (Some(found), None) if !entry.spoiled => entry.range = Some(found),
                (Some(_), None) => {}
            }
        }
    }
    Ok(folding
        .into_iter()
        .filter_map(|f| {
            let range = f.range?;
            Some(GeoBound {
                name: f.name,
                range,
            })
        })
        // ALLOC: one entry a bounded geo field.
        .collect())
}

/// The box a field's root bounds hold, when they are two four-byte dimensions.
fn range_of(field: &lucene_codecs::points::PointsField) -> Option<GeoRange> {
    box_of(
        (field.num_dims, field.num_index_dims, field.bytes_per_dim),
        &field.min_packed_value,
        &field.max_packed_value,
    )
}

fn box_of(shape: (i32, i32, i32), lo: &[u8], hi: &[u8]) -> Option<GeoRange> {
    if shape != (2, 2, 4) {
        return None;
    }
    Some(GeoRange {
        lat: (sortable(lo.get(..4)?)?, sortable(hi.get(..4)?)?),
        lon: (sortable(lo.get(4..8)?)?, sortable(hi.get(4..8)?)?),
    })
}

/// `NumericUtils.sortableBytesToInt`.
fn sortable(bytes: &[u8]) -> Option<i32> {
    let bytes: [u8; 4] = bytes.try_into().ok()?;
    Some(i32::from_be_bytes(bytes) ^ i32::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packed(lat: i32, lon: i32) -> Vec<u8> {
        let mut out = (lat ^ i32::MIN).to_be_bytes().to_vec();
        out.extend((lon ^ i32::MIN).to_be_bytes());
        out
    }

    #[test]
    fn two_four_byte_dimensions_give_the_box_and_any_other_shape_none() {
        let (lo, hi) = (packed(-5, i32::MIN), packed(7, i32::MAX));
        assert_eq!(
            box_of((2, 2, 4), &lo, &hi),
            Some(GeoRange {
                lat: (-5, 7),
                lon: (i32::MIN, i32::MAX)
            })
        );
        for shape in [(1, 1, 4), (2, 1, 4), (2, 2, 8), (7, 4, 4)] {
            assert_eq!(box_of(shape, &lo, &hi), None, "{shape:?}");
        }
        assert_eq!(box_of((2, 2, 4), &lo[..6], &hi), None);
        assert_eq!(box_of((2, 2, 4), &lo, &hi[..7]), None);
    }
}
