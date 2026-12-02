//! The `geo_point` field `g` of a [`Spec::with_geo`] index.

use lucene_codecs::field_infos::{DocValuesSkipIndexType, DocValuesType, FieldInfo};
use lucene_codecs::stored_fields::{FieldValue, StoredField};
use lucene_index::document::{LatLonDocValuesField, LatLonPoint};
use lucene_index::index_writer::{ExplicitDocument, IndexWriter};

use super::{Spec, vector_number};

/// The field's number: the first after the text fields; nested objects and vectors are not
/// combined with it.
fn number(spec: &Spec) -> i32 {
    vector_number(spec)
}

/// Document `i`'s `g`: on the equator, `i` half degrees east of the meridian, so its
/// distance from `(0, 0)` grows with `i`.
pub fn doc_geo(i: usize) -> (f64, f64) {
    // ARITH: test sizes are small; the conversion is exact.
    #[allow(clippy::cast_precision_loss)]
    let lon = i as f64 * 0.5;
    (0.0, lon)
}

/// The field's mapping, when `spec` has it.
pub(super) fn mapping(spec: &Spec, out: &mut String) {
    if spec.geo {
        out.push_str(r#","g":{"type":"geo_point"}"#);
    }
}

/// Document `i`'s value in its `_source`.
pub(super) fn source(spec: &Spec, i: usize, out: &mut String) {
    if spec.geo {
        let (lat, lon) = doc_geo(i);
        out.push_str(&format!(r#","g":{{"lat":{lat:?},"lon":{lon:?}}}"#));
    }
}

/// Registers the field with the writer.
pub(super) fn register(w: &mut IndexWriter<'_>, spec: &Spec) {
    if spec.geo {
        assert_eq!(spec.nested, 0, "a geo index holds no nested objects");
        assert!(spec.vectors.is_none(), "a geo index holds no vectors");
        w.register_field(
            FieldInfo::new("g", number(spec))
                .with_points(2, 2, 4)
                .with_doc_values(
                    DocValuesType::SortedNumeric,
                    DocValuesSkipIndexType::None,
                    -1,
                ),
        )
        .expect("g");
    }
}

/// Adds document `i`'s point and doc value, as the writer indexes a `geo_point`.
pub(super) fn fields(spec: &Spec, i: usize, doc: &mut ExplicitDocument) {
    if spec.geo {
        let (lat, lon) = doc_geo(i);
        doc.fields.doc_values.push(StoredField {
            field_number: number(spec),
            value: FieldValue::Long(LatLonDocValuesField::encode(lat, lon).expect("a point")),
        });
        doc.fields.points.push(StoredField {
            field_number: number(spec),
            value: FieldValue::Binary(LatLonPoint::encode(lat, lon).expect("a point").to_vec()),
        });
    }
}
