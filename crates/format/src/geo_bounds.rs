//! The box of a `geo_point` field in a published commit: the `geo` entry of
//! `field_bounds`, `"geo":{"loc":[lat_min,lat_max,lon_min,lon_max]}`, four
//! signed ints in Lucene's `LatLonPoint` sortable encoding, which is what a
//! geo point query compares.
//!
//! A box is only ever as small as its commit's points, and a field the
//! object does not name is judged as "maybe": the caps here drop whole
//! entries, never narrow one.

use crate::error::FormatError;
use crate::json::{Reader, Token};
use crate::json_write::push_string;

/// The most geo fields written.
pub const MAX_GEO_FIELDS: usize = 8;

/// The most bytes of geo entries written.
pub const MAX_GEO_BYTES: usize = 1024;

/// One geo field's box in a commit, in encoded ints.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GeoRange {
    /// Smallest and largest encoded latitude of any point.
    pub lat: (i32, i32),
    /// Smallest and largest encoded longitude of any point, as a plain range.
    pub lon: (i32, i32),
}

impl GeoRange {
    /// The smallest box holding both.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        Self {
            lat: (self.lat.0.min(other.lat.0), self.lat.1.max(other.lat.1)),
            lon: (self.lon.0.min(other.lon.0), self.lon.1.max(other.lon.1)),
        }
    }
}

/// A geo field's name and box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoBound {
    /// The field's full name.
    pub name: String,
    /// Its box.
    pub range: GeoRange,
}

/// `bounds` sorted by name, the first of a name kept, an empty name or a
/// box out of order dropped, and entries past the field and byte caps dropped.
pub(crate) fn normalise(mut bounds: Vec<GeoBound>) -> Vec<GeoBound> {
    bounds.retain(|b| {
        !b.name.is_empty() && b.range.lat.0 <= b.range.lat.1 && b.range.lon.0 <= b.range.lon.1
    });
    bounds.sort_by(|a, b| a.name.cmp(&b.name));
    bounds.dedup_by(|b, a| a.name == b.name);
    bounds.truncate(MAX_GEO_FIELDS);
    let mut spent = 0usize;
    bounds.retain(|b| {
        spent = spent.saturating_add(entry_len(&b.name));
        spent <= MAX_GEO_BYTES
    });
    bounds
}

/// The most bytes one entry takes: the name, a colon, brackets, commas and
/// four ints of at most 11 characters.
fn entry_len(name: &str) -> usize {
    // ALLOC: one scratch string at publish.
    let mut scratch = Vec::with_capacity(name.len().saturating_add(2));
    push_string(&mut scratch, name);
    scratch.len().saturating_add(2 + 4 * 11 + 3 + 1)
}

/// Bounds both sides have, over the union of the two boxes.
pub(crate) fn union(a: &[GeoBound], b: &[GeoBound]) -> Vec<GeoBound> {
    a.iter()
        .filter_map(|mine| {
            let theirs = b
                .binary_search_by(|t| t.name.as_str().cmp(&mine.name))
                .ok()
                .and_then(|at| b.get(at))?;
            Some(GeoBound {
                name: mine.name.clone(),
                range: mine.range.union(theirs.range),
            })
        })
        // ALLOC: one entry a geo field both bound, at most MAX_GEO_FIELDS.
        .collect()
}

/// Appends `,"geo":{...}`.
pub(crate) fn write(out: &mut Vec<u8>, bounds: &[GeoBound]) {
    out.extend_from_slice(b",\"geo\":{");
    for (i, b) in bounds.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        push_string(out, &b.name);
        let (lat, lon) = (b.range.lat, b.range.lon);
        // ALLOC: one short text an entry, at publish.
        out.extend_from_slice(format!(":[{},{},{},{}]", lat.0, lat.1, lon.0, lon.1).as_bytes());
    }
    out.push(b'}');
}

/// Reads the `geo` object into `out`; a malformed entry is skipped.
pub(crate) fn read(json: &mut Reader<'_>, out: &mut Vec<GeoBound>) -> Result<(), FormatError> {
    json.start_object("geo must be an object")?;
    while let Some(name) = json.next_field()? {
        let first = json.expect_token()?;
        if first != Token::StartArray {
            json.skip_after(&first)?;
            continue;
        }
        // ALLOC: four ints an entry.
        let mut ints: Vec<i32> = Vec::new();
        let mut valid = true;
        loop {
            match json.expect_token()? {
                Token::EndArray => break,
                Token::Int(v) => match i32::try_from(v) {
                    Ok(v) if ints.len() < 4 => ints.push(v),
                    _ => valid = false,
                },
                other => {
                    valid = false;
                    json.skip_after(&other)?;
                }
            }
        }
        if let (true, [a, b, c, d]) = (valid, ints.as_slice())
            && out.len() < MAX_GEO_FIELDS.saturating_mul(2)
        {
            // ALLOC: one entry a geo field, at most twice MAX_GEO_FIELDS before `normalise`.
            out.push(GeoBound {
                name: name.into_owned(),
                range: GeoRange {
                    lat: (*a, *b),
                    lon: (*c, *d),
                },
            });
        }
    }
    Ok(())
}
