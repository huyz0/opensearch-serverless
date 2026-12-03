//! The values a `value_count` of a `keyword` or `ip` field counts: each
//! document's ordinals in the field's sorted-set doc values, one for each
//! distinct value, as core's `ValueCountAggregator` counts
//! `SortedBinaryDocValues.docValueCount` over the `Bytes` values source.
//! Only how many there are matters, so the segment's own ordinals stand in
//! for the bytes and no term is read.

use lucene_aggs::bucket_aggs::{ScriptValues, ScriptValuesSource};
use lucene_search::directory_reader::SegmentReader;
use lucene_search::global_ords::{Ords, keyword_column};

/// A keyword or `ip` field's ordinals, read in place of a numeric column.
#[derive(Debug)]
pub(crate) struct OrdinalValues {
    field: String,
}

impl OrdinalValues {
    /// The ordinals of `field`.
    pub(crate) fn new(field: &str) -> Self {
        Self {
            // ALLOC: one field name an aggregation, bounded by the request's.
            field: field.to_owned(),
        }
    }
}

impl ScriptValuesSource for OrdinalValues {
    fn open<'a>(
        &self,
        reader: &'a SegmentReader,
    ) -> lucene_search::Result<Box<dyn ScriptValues + 'a>> {
        // ALLOC: one reader a segment an aggregation, freed with the segment's pass.
        Ok(Box::new(Segment {
            // The column alone: the count reads no term.
            ords: keyword_column(reader, &self.field)?.map_or(Ords::Absent, |(ords, _, _)| ords),
            // ALLOC: grows to the most values one document of the segment has.
            buf: Vec::new(),
        }))
    }
}

/// One segment's ordinals of the field.
struct Segment<'a> {
    ords: Ords<'a>,
    /// A multi-valued document's ordinals, before they are appended.
    buf: Vec<i64>,
}

impl ScriptValues for Segment<'_> {
    fn values(&mut self, doc: i32, out: &mut Vec<i64>) -> lucene_search::Result<()> {
        match &mut self.ords {
            Ords::Absent => {}
            Ords::Single(r) => {
                let value = match r.dense_value(doc) {
                    Some(v) => Some(v),
                    None => r.value(doc)?,
                };
                // ALLOC: the engine's per-document buffer, at most one value here.
                out.extend(value);
            }
            Ords::Multi(r) => {
                r.values(doc, &mut self.buf)?;
                // ALLOC: the engine's per-document buffer, one value a distinct value.
                out.extend_from_slice(&self.buf);
            }
        }
        Ok(())
    }

    fn mapped(
        &mut self,
        doc: i32,
        _inputs: &[f64],
        out: &mut Vec<i64>,
    ) -> lucene_search::Result<()> {
        self.values(doc, out)
    }
}

#[cfg(test)]
#[path = "ordinal_values_tests.rs"]
mod tests;
