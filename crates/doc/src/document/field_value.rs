//! The values a mapped field indexes, as `document::values` reads them.

use crate::mapping::Num;

/// One value a field indexes.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    /// A `text` field's text, to be analyzed.
    Text(String),
    /// A `keyword` field's term.
    Keyword(String),
    /// A number, of the field's type.
    Number(Num),
    /// A `date`, in milliseconds since the epoch.
    Date(i64),
    /// A `boolean`.
    Bool(bool),
    /// A `knn_vector`'s components.
    Vector(Vec<f32>),
    /// A `rank_feature`'s value, as `FeatureField` takes it.
    Feature(f32),
    /// A term of a `join` field or of one of its parent-id fields: one
    /// untokenized term with sorted doc values.
    JoinKey(String),
    /// A term of a percolator field's `extraction_result` sub-field
    /// (`PercolatorFieldMapper.processQuery`): untokenized, docs only.
    Extraction(&'static str),
    /// A term of a percolator field's `extracted_terms` sub-field, `f\0v`:
    /// untokenized, docs only.
    ExtractedTerm(Vec<u8>),
    /// A percolator field's `minimum_should_match_field`: a NUMERIC doc
    /// value alone (`NumericDocValuesField`).
    ExtractionMinimum(i64),
    /// The path of a field whose mapper adds `_field_names` itself
    /// (`createFieldNamesField`), with nothing else.
    FieldName,
    /// An `ip`'s 16 bytes (`InetAddressPoint.encode`).
    Ip(crate::ip::Encoded),
    /// A `geo_point`'s latitude and longitude.
    GeoPoint {
        /// Degrees north.
        lat: f64,
        /// Degrees east.
        lon: f64,
    },
    /// A `geo_shape` value: its `LatLonShape` triangles, packed, and the
    /// shape doc value's bytes when the field has doc values.
    GeoShape {
        /// `ShapeField.Triangle`'s packed points.
        triangles: Vec<[u8; 28]>,
        /// `LatLonShape.createDocValueField`'s binary value.
        doc_value: Option<Vec<u8>>,
    },
}

/// What a field takes from one value.
#[derive(Clone, Debug, PartialEq)]
pub enum Taken {
    /// A value to index.
    Value(FieldValue),
    /// Nothing: a `null` with no `null_value`, or a keyword over its
    /// `ignore_above`, which `KeywordFieldMapper` drops without adding the
    /// field to `_ignored`.
    Nothing,
}
