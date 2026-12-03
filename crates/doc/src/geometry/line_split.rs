//! `GeoLineDecomposer`: a line cut where it crosses the antimeridian, each
//! piece shifted back into `[-180, 180]`.

use super::normalize::{centered_modulus, normalize_point};
use super::{Line, MappingError, java_compare};

const DATELINE: f64 = 180.0;

/// `decomposeMultiLine` and `decomposeLine`: each line's pieces, in order.
pub(super) fn split_lines<'a>(
    lines: impl IntoIterator<Item = &'a Line>,
    out: &mut Vec<Line>,
) -> Result<(), MappingError> {
    for line in lines {
        split_line(line, out)?;
    }
    Ok(())
}

/// `decomposeLine`: latitudes folded over the poles, longitudes kept, then cut.
fn split_line(line: &Line, out: &mut Vec<Line>) -> Result<(), MappingError> {
    if line.is_empty() {
        return Ok(());
    }
    // ALLOC: two axes of the line's points, bounded by the document's bytes.
    let mut lons = Vec::with_capacity(line.len());
    // ALLOC: as `lons`.
    let mut lats = Vec::with_capacity(line.len());
    for (&x, &y) in line.x.iter().zip(&line.y) {
        let (lon, lat) = normalize_point(x, y, false, true);
        lons.push(lon);
        lats.push(lat);
    }
    decompose(&mut lons, &mut lats, out)
}

/// `Math.round` into a double: halves round up, NaN to 0, and the `long`
/// it returns saturated at `Long.MIN_VALUE` and `Long.MAX_VALUE`.
fn java_round(x: f64) -> f64 {
    // `Long.MAX_VALUE` as a double is 2^63, as is `-Long.MIN_VALUE`.
    const LONG: f64 = 9_223_372_036_854_775_808.0;
    if x.is_nan() {
        return 0.0;
    }
    let floor = x.floor();
    let rounded = if x - floor >= 0.5 { floor + 1.0 } else { floor };
    rounded.clamp(-LONG, LONG)
}

/// Pieces a line may be cut into beyond two a point: a line wrapping the
/// globe this many times is refused rather than cut without bound.
const MAX_EXTRA_PIECES: usize = 4096;

/// The refusal where Java would cut without bound or loop forever.
fn too_many_crossings() -> MappingError {
    MappingError::invalid_shape("line crosses the dateline too many times")
}

/// `calculateShift`: the whole turns that bring `lon` into range, `180`
/// itself shifted down unless `include180`.
fn shift_of(lon: f64, include180: bool) -> f64 {
    let normalized = centered_modulus(lon, 360.0);
    let mut shift = java_round(normalized - lon);
    if !include180 && normalized == 180.0 {
        shift -= 360.0;
    }
    shift
}

/// `intersection`: where `p1x`..`p2x` crosses the dateline, strictly inside.
fn crossing(p1x: f64, p2x: f64) -> Option<f64> {
    if p1x == p2x {
        return None;
    }
    let t = ((if p1x < p2x { DATELINE } else { -DATELINE }) - p1x) / (p2x - p1x);
    if t >= 1.0 || t <= 0.0 || t.is_nan() {
        None
    } else {
        Some(t)
    }
}

/// `performShift`.
fn shifted(shift: f64, mut lons: Vec<f64>) -> Vec<f64> {
    if shift != 0.0 {
        for lon in &mut lons {
            *lon += shift;
        }
    }
    lons
}

/// A piece `from..to` of the arrays, shifted, as a line.
fn piece(
    lons: &[f64],
    lats: &[f64],
    (from, to): (usize, usize),
    shift: f64,
) -> Result<Line, MappingError> {
    let part = |v: &[f64]| v.get(from..to).unwrap_or_default().to_vec();
    Line::new(shifted(shift, part(lons)), part(lats), None)
}

/// `decompose`.
fn decompose(lons: &mut [f64], lats: &mut [f64], out: &mut Vec<Line>) -> Result<(), MappingError> {
    let len = lons.len();
    let at = |v: &[f64], i: usize| v.get(i).copied().unwrap_or(f64::NAN);
    let mut offset = 0usize;
    let mut shift = 0.0;
    let mut i = 1usize;
    let pieces_before = out.len();
    let max_pieces = len.saturating_mul(2).saturating_add(MAX_EXTRA_PIECES);
    while i < len {
        if out.len().saturating_sub(pieces_before) > max_pieces {
            return Err(too_many_crossings());
        }
        let (prev, cur) = (at(lons, i.saturating_sub(1)), at(lons, i));
        // `Double.compare`: east, west or neither.
        let direction = java_compare(cur, prev);
        let (west, east) = (direction.is_lt(), direction.is_gt());
        let new_shift = shift_of(prev, west);
        if i.saturating_sub(offset) > 1 && new_shift != shift {
            // ALLOC: one piece a crossing, at most `max_pieces`.
            out.push(piece(lons, lats, (offset, i), shift)?);
            shift = new_shift;
            offset = i.saturating_sub(1);
        } else {
            shift = new_shift;
            match crossing(prev + shift, cur + shift) {
                Some(t) => {
                    let end_lon = (if east { DATELINE } else { -DATELINE }) - shift;
                    if end_lon == prev {
                        // Rounding left the cut where it was, so the next
                        // pass would find the same crossing; Java loops.
                        return Err(too_many_crossings());
                    }
                    let (lat0, lat1) = (at(lats, i.saturating_sub(1)), at(lats, i));
                    let end_lat = lat0 + (lat1 - lat0) * t;
                    let mut part_lons = lons.get(offset..=i).unwrap_or_default().to_vec();
                    let mut part_lats = lats.get(offset..=i).unwrap_or_default().to_vec();
                    if let Some(l) = part_lons.last_mut() {
                        *l = end_lon;
                    }
                    if let Some(l) = part_lats.last_mut() {
                        *l = end_lat;
                    }
                    if let Some(l) = lons.get_mut(i.saturating_sub(1)) {
                        *l = end_lon;
                    }
                    if let Some(l) = lats.get_mut(i.saturating_sub(1)) {
                        *l = end_lat;
                    }
                    out.push(Line::new(shifted(shift, part_lons), part_lats, None)?);
                    offset = i.saturating_sub(1);
                }
                None => i = i.saturating_add(1),
            }
        }
    }
    if offset == 0 {
        out.push(Line::new(
            shifted(shift, lons.to_vec()),
            lats.to_vec(),
            None,
        )?);
    } else if offset < len.saturating_sub(1) {
        out.push(piece(lons, lats, (offset, len), shift)?);
    }
    Ok(())
}
