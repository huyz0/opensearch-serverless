//! One Lucene document as it is built: stored values in order, each
//! field's postings, doc values and points.

use std::collections::HashMap;

use lucene_codecs::field_infos::IndexOptions;
use lucene_codecs::stored_fields::{FieldValue as Stored, StoredField};
use lucene_index::document::{LatLonDocValuesField, LatLonPoint};
use lucene_index::index_writer::{DocumentVector, ExplicitDocument, ExplicitFields};

use lucene_util::half_float::half_float_to_sortable_short;

use super::Indexer;

/// `IndexWriter.MAX_TERM_LENGTH`: the longest value a field of bytes holds.
const MAX_TERM_LENGTH: usize = 32_766;

/// Separates the values of a `wildcard` field's document (lucene-rust's `VALUE_SEPARATOR`).
const WILDCARD_SEPARATOR: u8 = lucene_codecs::substring::VALUE_SEPARATOR;
use super::encode::{
    double_to_sortable_long, float_to_sortable_int, int_point, long_point, short_point,
};
use super::exact_kind::ExactKind;
use super::fields::Spec;
use super::invert::Inverted;
use super::meta_field::MetaField;
use super::numbers::FieldNumbers;
use crate::document::FieldValue;
use crate::mapping::MappingError;
use crate::mapping::json::java_double;

/// Lucene's refusal of a coordinate it cannot encode.
fn geo_error(e: impl std::fmt::Display) -> MappingError {
    // ALLOC: error path; one message.
    MappingError::illegal_argument(&e.to_string())
}

/// A Lucene document under construction.
#[derive(Default)]
pub(super) struct Builder {
    stored: Vec<StoredField>,
    /// Fields with postings, in the order first added.
    inverted: Vec<Inverted>,
    /// Where each field number's postings sit in `inverted`.
    inverted_at: HashMap<i32, usize>,
    pub(super) doc_values: Vec<StoredField>,
    points: Vec<StoredField>,
    vectors: Vec<DocumentVector>,
    /// Whether a field that indexes positions is inverted with offsets too,
    /// for term vectors computed from a source.
    pub(super) offsets: bool,
}

impl Builder {
    pub(super) fn stored(&mut self, number: i32, value: Stored) {
        // ALLOC: one stored value, bounded by the document's bytes.
        self.stored.push(StoredField {
            field_number: number,
            value,
        });
    }

    pub(super) fn vector(&mut self, name: &str, components: &[f32], byte: bool) {
        // ALLOC: one vector, at most one a vector field of the document; bounded by the dimension.
        self.vectors.push(if byte {
            // The components were checked whole and within the byte range when the value was read.
            #[allow(clippy::cast_possible_truncation)]
            DocumentVector::byte(name, components.iter().map(|c| *c as i8 as u8).collect())
        } else {
            DocumentVector::float32(name, components.to_vec())
        });
    }

    pub(super) fn doc_value(&mut self, number: i32, value: i64) {
        // ALLOC: one doc value, at most one a value of the document.
        self.doc_values.push(StoredField {
            field_number: number,
            value: Stored::Long(value),
        });
    }

    pub(super) fn point(&mut self, number: i32, packed: Vec<u8>) {
        // ALLOC: one point, at most one a value of the document.
        self.points.push(StoredField {
            field_number: number,
            value: Stored::Binary(packed),
        });
    }

    pub(super) fn number(
        &mut self,
        number: i32,
        spec: &Spec,
        point: Vec<u8>,
        doc_value: i64,
        stored: Stored,
    ) {
        if spec.points {
            self.point(number, point);
        }
        if spec.doc_values {
            self.doc_value(number, doc_value);
        }
        if spec.store {
            self.stored(number, stored);
        }
    }

    /// A `float`: its sortable int, as the point and the doc value.
    pub(super) fn float(&mut self, number: i32, spec: &Spec, f: f32) {
        let s = float_to_sortable_int(f);
        self.number(number, spec, int_point(s), i64::from(s), Stored::Float(f));
    }

    /// A `double`: its sortable long, as the point and the doc value.
    pub(super) fn double(&mut self, number: i32, spec: &Spec, d: f64) {
        let s = double_to_sortable_long(d);
        self.number(number, spec, long_point(s), s, Stored::Double(d));
    }

    /// A `geo_point`: a `LatLonPoint`, a `LatLonDocValuesField` and the
    /// stored `"lat, lon"` text.
    pub(super) fn geo_point(
        &mut self,
        number: i32,
        spec: &Spec,
        lat: f64,
        lon: f64,
    ) -> Result<(), MappingError> {
        if spec.points {
            self.point(
                number,
                LatLonPoint::encode(lat, lon).map_err(geo_error)?.to_vec(),
            );
        }
        if spec.doc_values {
            self.doc_value(
                number,
                LatLonDocValuesField::encode(lat, lon).map_err(geo_error)?,
            );
        }
        if spec.store {
            // ALLOC: one stored value, a short text.
            self.stored(
                number,
                Stored::String(format!("{}, {}", java_double(lat), java_double(lon))),
            );
        }
        Ok(())
    }

    /// A `geo_shape` value: each triangle a point, and the shape doc value.
    /// A second value with a doc value is Lucene's refusal of a second
    /// binary doc value in one document, as `GeoShapeFieldMapper` adds one a
    /// value.
    pub(super) fn geo_shape(
        &mut self,
        number: i32,
        name: &str,
        value: &FieldValue,
    ) -> Result<(), MappingError> {
        let FieldValue::GeoShape {
            triangles,
            doc_value,
        } = value
        else {
            return Ok(());
        };
        for t in triangles {
            self.point(number, t.to_vec());
        }
        if let Some(bytes) = doc_value {
            self.binary_doc_value(number, name, || bytes.to_vec())?;
        }
        Ok(())
    }

    pub(super) fn exact_vector(
        &mut self,
        number: i32,
        name: &str,
        components: &[f32],
        kind: ExactKind,
    ) -> Result<(), MappingError> {
        self.binary_doc_value(number, name, || {
            let width = match kind {
                ExactKind::Float => 4,
                ExactKind::HalfFloat => 2,
                ExactKind::Bytes => 1,
            };
            // ALLOC: at most four bytes per mapped vector component, charged to the document.
            let mut bytes = Vec::with_capacity(components.len().saturating_mul(width));
            for &component in components {
                match kind {
                    ExactKind::Float => bytes.extend_from_slice(&component.to_be_bytes()),
                    ExactKind::HalfFloat => bytes.extend_from_slice(&half_float_bits(component)),
                    // The components were checked whole and within the byte range when the value was read.
                    #[allow(clippy::cast_possible_truncation)]
                    ExactKind::Bytes => bytes.push(component as i8 as u8),
                }
            }
            bytes
        })
    }

    /// A `wildcard` value as a binary doc value (the values of a document
    /// joined, see [`WILDCARD_SEPARATOR`]); a value over the largest
    /// term a Lucene index accepts is refused as a keyword's is.
    pub(super) fn wildcard(
        &mut self,
        number: i32,
        name: &str,
        value: &str,
    ) -> Result<(), MappingError> {
        if value.len() > MAX_TERM_LENGTH {
            // ALLOC: error path; one message.
            return Err(MappingError::illegal_argument(&format!(
                "Document contains at least one immense term in field=\"{name}\" (whose UTF8 encoding is longer than the max length {MAX_TERM_LENGTH})"
            )));
        }
        // A later value joins the earlier ones: sorted and without repeats, as a
        // sorted set holds them, each separated by a byte text never holds.
        if let Some(StoredField {
            value: Stored::Binary(joined),
            ..
        }) = self
            .doc_values
            .iter_mut()
            .find(|d| d.field_number == number)
        {
            // ALLOC: the document's values of one field, bounded by MAX_TERM_LENGTH below.
            let mut values: Vec<&[u8]> = joined.split(|&b| b == WILDCARD_SEPARATOR).collect();
            if !values.contains(&value.as_bytes()) {
                values.push(value.as_bytes());
                values.sort_unstable();
            }
            // ALLOC: the joined value, checked against MAX_TERM_LENGTH below.
            let mut next = values.join(&WILDCARD_SEPARATOR);
            if next.len() > MAX_TERM_LENGTH {
                // ALLOC: error path; one message.
                return Err(MappingError::illegal_argument(&format!(
                    "Document contains at least one immense term in field=\"{name}\" (the values of a wildcard field together are longer than the max length {MAX_TERM_LENGTH})"
                )));
            }
            std::mem::swap(joined, &mut next);
            return Ok(());
        }
        // ALLOC: one value, bounded by the document's bytes.
        self.binary_doc_value(number, name, || value.as_bytes().to_vec())
    }

    fn binary_doc_value(
        &mut self,
        number: i32,
        name: &str,
        bytes: impl FnOnce() -> Vec<u8>,
    ) -> Result<(), MappingError> {
        if self.doc_values.iter().any(|d| d.field_number == number) {
            // ALLOC: error path; one message.
            return Err(MappingError::illegal_argument(&format!(
                "DocValuesField \"{name}\" appears more than once in this document (only one value is allowed per field)"
            )));
        }
        // ALLOC: one binary value a field, bounded by the document.
        self.doc_values.push(StoredField {
            field_number: number,
            value: Stored::Binary(bytes()),
        });
        Ok(())
    }

    /// A `half_float`: its sortable short in a 2-byte point and as the doc value.
    /// `KeywordFieldMapper.parseCreateField`: the term inverted, stored and
    /// as a sorted-set doc value, as the field asks.
    pub(super) fn keyword(&mut self, number: i32, spec: &Spec, term: &str) {
        if spec.inverted() {
            self.inverted(number, spec).keyword(term.as_bytes());
        }
        if spec.store {
            // ALLOC: one stored value, bounded by the document's bytes.
            self.stored(number, Stored::Binary(term.as_bytes().to_vec()));
        }
        if spec.doc_values {
            // ALLOC: one doc value, bounded by the document's bytes.
            self.doc_values.push(StoredField {
                field_number: number,
                value: Stored::Binary(term.as_bytes().to_vec()),
            });
        }
    }

    /// `IpFieldMapper.parseCreateField`: the point and the doc value (one
    /// `InetAddressField` when both), and the stored bytes.
    pub(super) fn ip(&mut self, number: i32, spec: &Spec, bytes: &crate::ip::Encoded) {
        if spec.points {
            self.point(number, bytes.to_vec());
        }
        if spec.doc_values {
            // ALLOC: one doc value, 16 bytes.
            self.doc_values.push(StoredField {
                field_number: number,
                value: Stored::Binary(bytes.to_vec()),
            });
        }
        if spec.store {
            self.stored(number, Stored::Binary(bytes.to_vec()));
        }
    }

    pub(super) fn half_float(&mut self, number: i32, spec: &Spec, f: f32) {
        let s = half_float_to_sortable_short(f);
        self.number(number, spec, short_point(s), i64::from(s), Stored::Float(f));
    }

    /// The postings of field `number`, created on its first value.
    pub(super) fn inverted(&mut self, number: i32, spec: &Spec) -> &mut Inverted {
        let len = self.inverted.len();
        // ALLOC: one entry an indexed field of the document.
        let i = *self.inverted_at.entry(number).or_insert(len);
        if i == len {
            // ALLOC: as above.
            // Term vectors computed from a source record positions and offsets
            // of every field, as stock's in-memory index of the document does.
            let options = if self.offsets {
                IndexOptions::DocsAndFreqsAndPositionsAndOffsets
            } else {
                spec.index_options
            };
            self.inverted
                .push(Inverted::new(number, options, spec.norms));
        }
        &mut self.inverted[i]
    }

    /// A metadata field's one untokenized term.
    pub(super) fn term(&mut self, number: i32, term: &[u8]) {
        self.inverted(number, &Spec::meta_term()).keyword(term);
    }

    /// A `rank_feature` value of the field `name`: the term `name` of the
    /// `_feature` field `number`, at `FeatureField`'s frequency of `value`
    /// (`floatToIntBits(value) >>> 15`, positive for the normal floats the
    /// value was checked to be).
    pub(super) fn feature(&mut self, number: i32, name: &str, value: f32) {
        let spec = Spec {
            index_options: IndexOptions::DocsAndFreqs,
            ..Spec::meta_term()
        };
        let freq = i32::try_from(value.to_bits() >> 15).unwrap_or(i32::MAX);
        self.inverted(number, &spec).feature(name.as_bytes(), freq);
    }

    /// A join field's term, or a parent-id field's (`ParentIdFieldMapper`):
    /// untokenized, docs only, with sorted doc values.
    fn join_key(&mut self, number: i32, term: &str) {
        self.inverted(number, &Spec::join_term())
            .keyword(term.as_bytes());
        // ALLOC: one doc value, bounded by the document's bytes.
        self.doc_values.push(StoredField {
            field_number: number,
            value: Stored::Binary(term.as_bytes().to_vec()),
        });
    }

    pub(super) fn finish(self) -> (ExplicitDocument, Vec<DocumentVector>) {
        // ALLOC: one entry an indexed field of the document.
        let mut inverted = Vec::with_capacity(self.inverted.len());
        // ALLOC: one entry a field whose values gave no token.
        let mut registered = Vec::new();
        for field in self.inverted {
            match field.finish() {
                Ok(f) => inverted.push(f),
                Err(number) => registered.push(number),
            }
        }
        let document = ExplicitDocument {
            stored: self.stored,
            fields: ExplicitFields {
                inverted,
                doc_values: self.doc_values,
                points: self.points,
                registered,
                ..ExplicitFields::default()
            },
        };
        (document, self.vectors)
    }
}

impl Indexer {
    /// Adds a value whose field is not a mapped leaf of its own: a
    /// `rank_feature`'s term of `_feature`, a join term, a percolator's
    /// extraction terms and minimum, or a path of `_field_names`. False for
    /// any other value.
    pub(super) fn add_term_only(
        &mut self,
        numbers: &mut dyn FieldNumbers,
        out: &mut Builder,
        name: &str,
        value: &FieldValue,
    ) -> Result<bool, MappingError> {
        match value {
            FieldValue::Feature(v) => {
                let n = self.meta(numbers, MetaField::Feature)?;
                out.feature(n, name, *v);
            }
            FieldValue::JoinKey(term) => {
                let n = self.slot(numbers, name, Some(Spec::join_term()), None)?;
                out.join_key(n, term);
            }
            FieldValue::Extraction(term) => {
                let n = self.slot(numbers, name, Some(Spec::meta_term()), None)?;
                out.term(n, term.as_bytes());
            }
            FieldValue::ExtractedTerm(term) => {
                let n = self.slot(numbers, name, Some(Spec::meta_term()), None)?;
                out.term(n, term);
            }
            FieldValue::ExtractionMinimum(msm) => {
                let n = self.slot(numbers, name, Some(Spec::numeric_doc_value()), None)?;
                out.doc_value(n, *msm);
            }
            FieldValue::FieldName => self.field_names(numbers, out, name)?,
            _ => return Ok(false),
        }
        Ok(true)
    }

    /// `_field_names`' terms for the field `name`: its path and each parent's
    /// (`FieldNamesFieldMapper.extractFieldNames`).
    pub(super) fn field_names(
        &mut self,
        numbers: &mut dyn FieldNumbers,
        out: &mut Builder,
        name: &str,
    ) -> Result<(), MappingError> {
        let n = self.meta(numbers, MetaField::FieldNames)?;
        let mut end = 0;
        while let Some(dot) = name.get(end..).and_then(|rest| rest.find('.')) {
            end = end.saturating_add(dot);
            out.term(n, name.get(..end).unwrap_or(name).as_bytes());
            end = end.saturating_add(1);
        }
        out.term(n, name.as_bytes());
        Ok(())
    }
}

/// `Float.floatToFloat16`'s bits, low byte first, as the k-NN plugin's half
/// float serializer writes them.
fn half_float_bits(component: f32) -> [u8; 2] {
    let sortable = half_float_to_sortable_short(component);
    // `sortableShortBits` is its own inverse.
    (sortable ^ ((sortable >> 15) & 0x7fff)).to_le_bytes()
}
