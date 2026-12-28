//! A `geo_distance` aggregation's values: each document's distances from the
//! origin in the unit asked for (`GeoDistanceAggregationBuilder`'s
//! `DistanceSource`), as the sortable longs of the doubles, which the
//! engine's `range` node counts as it counts a `double` field's values.

use std::sync::Arc;

use lucene_aggs::bucket_aggs::{ScriptValues, ScriptValuesSource};
use lucene_codecs::doc_values::{NumericReader, SortedNumericReader};
use lucene_search::Result;
use lucene_search::directory_reader::SegmentReader;
use lucene_search::document::geo::{DistanceMode, OpenSearchGeoDistanceSort};
use lucene_util::geo::GeoEncodingUtils;
use lucene_util::numeric_utils::double_to_sortable_long;

use crate::aggs::bucket::geo_distance::GeoDistanceSpec;

/// The distances of a `geo_point` field's points from one origin.
#[derive(Debug)]
pub struct GeoDistanceSource {
    field: String,
    sort: OpenSearchGeoDistanceSort,
    /// `missing`, packed as a doc value is.
    missing: Option<i64>,
}

/// A `LatLonDocValuesField`'s long for a point.
fn pack(lat: f64, lon: f64) -> Option<i64> {
    let lat = GeoEncodingUtils::encode_latitude(lat).ok()?;
    let lon = GeoEncodingUtils::encode_longitude(lon).ok()?;
    Some((i64::from(lat) << 32) | (i64::from(lon) & 0xFFFF_FFFF))
}

/// The engine's values source for `field` measured as `spec` says.
pub fn source(field: &str, spec: &GeoDistanceSpec) -> Arc<dyn ScriptValuesSource> {
    // ALLOC: one source an aggregation, bounded by the request's.
    Arc::new(GeoDistanceSource {
        field: field.to_owned(),
        sort: OpenSearchGeoDistanceSort {
            // ALLOC: one origin.
            origins: vec![spec.origin],
            unit_meters: spec.unit_meters,
            mode: DistanceMode::Min,
            plane: spec.plane,
        },
        missing: spec.missing.and_then(|(lat, lon)| pack(lat, lon)),
    })
}

enum Column<'a> {
    Absent,
    Single(Box<NumericReader<'a>>),
    Multi(Box<SortedNumericReader<'a>>),
}

struct Distances<'a> {
    column: Column<'a>,
    sort: OpenSearchGeoDistanceSort,
    missing: Option<i64>,
    packed: Vec<i64>,
    scratch: Vec<f64>,
}

impl ScriptValuesSource for GeoDistanceSource {
    fn open<'a>(&self, reader: &'a SegmentReader) -> Result<Box<dyn ScriptValues + 'a>> {
        let column = match reader
            .field_infos()
            .fields
            .iter()
            .find(|i| i.name == self.field)
            .and_then(|info| {
                reader
                    .doc_values_for_field(info.number)
                    .map(|(meta, data)| (info.number, meta, data))
            }) {
            Some((number, meta, data)) => {
                // ALLOC: one reader a segment, which the search holds for the segment.
                if let Some(e) = meta.sorted_numeric_entry(number) {
                    if e.addresses.is_none() {
                        // ALLOC: as above.
                        Column::Single(Box::new(NumericReader::new(data, &e.numeric)))
                    } else {
                        // ALLOC: as above.
                        Column::Multi(Box::new(SortedNumericReader::new(data, e)))
                    }
                } else if let Some(e) = meta.numeric_entry(number) {
                    // ALLOC: as above.
                    Column::Single(Box::new(NumericReader::new(data, e)))
                } else {
                    Column::Absent
                }
            }
            None => Column::Absent,
        };
        // ALLOC: one cursor a segment, as above.
        Ok(Box::new(Distances {
            column,
            sort: self.sort.clone(),
            missing: self.missing,
            // ALLOC: empty; grows to the most points one document holds.
            packed: Vec::new(),
            // ALLOC: empty; grows to the most points one document holds.
            scratch: Vec::new(),
        }))
    }
}

impl ScriptValues for Distances<'_> {
    fn values(&mut self, doc: i32, out: &mut Vec<i64>) -> Result<()> {
        self.packed.clear();
        match &mut self.column {
            Column::Absent => {}
            Column::Single(r) => {
                if let Some(v) = r.value(doc)? {
                    self.packed.push(v);
                }
            }
            Column::Multi(r) => r.values(doc, &mut self.packed)?,
        }
        if self.packed.is_empty() {
            self.packed.extend(self.missing);
        }
        if self.packed.is_empty() {
            return Ok(());
        }
        self.sort.distances(&self.packed, &mut self.scratch);
        out.extend(self.scratch.iter().map(|d| double_to_sortable_long(*d)));
        Ok(())
    }

    fn mapped(&mut self, _doc: i32, _inputs: &[f64], _out: &mut Vec<i64>) -> Result<()> {
        Ok(())
    }
}
