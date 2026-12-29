//! What each mapped field puts in a Lucene document, read from its mapping
//! once a segment: the shape of its values, and the `FieldInfo` the
//! engine registers it with, as each field mapper's Lucene field types
//! give it.

use lucene_codecs::field_infos::{
    DocValuesSkipIndexType, DocValuesType, FieldInfo, IndexOptions, VectorEncoding,
    VectorSimilarityFunction,
};

use crate::mapping::{FieldType, Leaf, NumType, Value};

/// `TextFieldMapper.Defaults.POSITION_INCREMENT_GAP`, used when the
/// mapping leaves the analyzer's gap.
pub const POSITION_INCREMENT_GAP: i32 = 100;

/// `DataStreamFieldMapper`'s timestamp field, which a date gets a
/// doc-values skip index on (`isSkiplistDefaultEnabled`).
const TIMESTAMP_FIELD: &str = "@timestamp";

/// How a field's values become Lucene fields.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// Analyzed text, with its position increment gap.
    Text {
        /// The gap between two values' positions.
        gap: i32,
    },
    /// One term a value.
    Keyword,
    /// A 4-byte point: byte, short, integer.
    Int,
    /// An 8-byte point: long.
    Long,
    /// A float, sortable as an int.
    Float,
    /// A half-precision float, sortable as a short, in a 2-byte point.
    HalfFloat,
    /// A `scaled_float`: the scaled long, in an 8-byte point.
    Scaled,
    /// A double, sortable as a long.
    Double,
    /// Milliseconds as a long.
    Date,
    /// `T` or `F`.
    Bool,
    /// A float vector, in a Lucene HNSW graph.
    Vector,
    /// A vector as a binary doc value, encoded as its `data_type` says.
    ExactVector(super::exact_kind::ExactKind),
    /// An `ip`: a 16-byte point and a sorted-set doc value of the same bytes.
    Ip,
    /// A `geo_point`: a two-dimension point and a packed doc value.
    GeoPoint,
    /// A `geo_shape`: seven-dimension triangle points, four indexed, and a
    /// binary shape doc value.
    Triangles,
    /// A `rank_feature`: a term of `_feature`, not a field of its own.
    Feature,
    /// A `join` field's or a parent-id field's term: untokenized, with
    /// sorted doc values.
    Join,
    /// A NUMERIC doc value alone: a percolator field's minimum.
    Numeric,
    /// A `wildcard` field: one BINARY doc value in the trigram block format,
    /// in blocks of `2^shift` documents.
    Wildcard {
        /// The block size's power of two.
        shift: u8,
    },
}

/// What a `knn_vector` field gives its `FieldInfo` and its graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VectorSpec {
    /// The vector's length.
    pub dimension: i32,
    /// What the space type scores with.
    pub similarity: VectorSimilarityFunction,
    /// The graph's maximum connections a node (`m`).
    pub m: i32,
    /// The graph's beam width while building (`ef_construction`).
    pub beam_width: i32,
    /// The explicit native segment format, if selected.
    pub native: Option<NativeVectorFormat>,
    /// The shared model the field is clustered by, for a field that names one.
    pub model: Option<ModelSpec>,
    /// Whether the vectors are bytes (`data_type: byte`), not floats.
    pub byte: bool,
    /// The disk HNSW code quantizer's wire number.
    pub quantizer: u8,
}

/// Segment formats offered by the explicit extended mapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeVectorFormat {
    /// Segment-trained inverted file index.
    Ivf,
    /// Page-aligned HNSW graph layout.
    DiskHnsw,
    /// The plugin's HNSW graph over vectors stored as half floats (`data_type: half_float`).
    HalfFloat,
    /// The plugin's HNSW graph over bit vectors scored by Hamming distance (`data_type: binary`).
    Hamming,
}

/// What a model-mapped field records of its model: the format's quantizer and
/// the model's checksum, so a replaced model registers the field again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ModelSpec {
    /// The IVF quantizer wire number.
    pub quantizer: u8,
    /// The CRC-32 of the model's blob.
    pub crc: u32,
}

/// The plugin's defaults for a `lucene` method: `KNNConstants`'
/// `DEFAULT_METHOD_PARAMETER_M` and `DEFAULT_EF_CONSTRUCTION`.
const DEFAULT_M: i32 = 16;
const DEFAULT_EF_CONSTRUCTION: i32 = 100;

impl VectorSpec {
    fn of(leaf: &Leaf) -> Self {
        let binary = matches!(leaf.get("data_type"), Some(Value::Str(t)) if t == "BINARY");
        let dimension = match leaf.get("dimension") {
            // A binary field's dimension is in bits; the stored vector is a byte for eight.
            Some(Value::Int(d)) if binary => d / 8,
            Some(Value::Int(d)) => *d,
            _ => 0,
        };
        let (space, m, beam_width) = match leaf.get("method") {
            Some(Value::Method(method)) => (
                method.space.as_deref().unwrap_or("l2"),
                method.int_param("m").unwrap_or(DEFAULT_M),
                method
                    .int_param("ef_construction")
                    .unwrap_or(DEFAULT_EF_CONSTRUCTION),
            ),
            // No method: the default, whose space is the field's own.
            _ => (
                leaf.get("space_type").and_then(Value::text).unwrap_or("l2"),
                DEFAULT_M,
                DEFAULT_EF_CONSTRUCTION,
            ),
        };
        let similarity = match space {
            "cosinesimil" => VectorSimilarityFunction::Cosine,
            "innerproduct" => VectorSimilarityFunction::MaximumInnerProduct,
            _ => VectorSimilarityFunction::Euclidean,
        };
        Self {
            dimension,
            similarity,
            m,
            beam_width,
            native: match leaf.get("method") {
                Some(Value::Method(method)) if method.engine.as_deref() == Some("extended") => {
                    match method.name.as_str() {
                        "ivf" => Some(NativeVectorFormat::Ivf),
                        "disk_hnsw" => Some(NativeVectorFormat::DiskHnsw),
                        _ => None,
                    }
                }
                _ if binary => Some(NativeVectorFormat::Hamming),
                _ if matches!(leaf.get("data_type"), Some(Value::Str(t)) if t == "HALF_FLOAT") => {
                    Some(NativeVectorFormat::HalfFloat)
                }
                _ => None,
            },
            model: None,
            byte: binary || matches!(leaf.get("data_type"), Some(Value::Str(t)) if t == "BYTE"),
            quantizer: super::numbers::method_quantizer(leaf),
        }
    }
}

/// One mapped field as the engine sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Spec {
    /// How values become Lucene fields.
    pub shape: Shape,
    /// What its postings keep; `None` when it is not indexed as terms.
    pub index_options: IndexOptions,
    /// Whether it has points.
    pub points: bool,
    /// Whether it keeps norms.
    pub norms: bool,
    /// Whether it has doc values.
    pub doc_values: bool,
    /// Whether its values are stored.
    pub store: bool,
    /// The vector it indexes, for a `knn_vector`.
    pub vector: Option<VectorSpec>,
}

fn flag(leaf: &Leaf, name: &str) -> bool {
    leaf.get(name).is_some_and(Value::flag)
}

/// A keyword's `index_options`: `docs`, or `freqs` (`TextParams.toIndexOptions`).
fn keyword_options(leaf: &Leaf) -> IndexOptions {
    match leaf.get("index_options").and_then(Value::text) {
        Some("freqs") => IndexOptions::DocsAndFreqs,
        _ => IndexOptions::Docs,
    }
}

fn text_options(leaf: &Leaf) -> IndexOptions {
    match leaf.get("index_options").and_then(Value::text) {
        Some("docs") => IndexOptions::Docs,
        Some("freqs") => IndexOptions::DocsAndFreqs,
        Some("offsets") => IndexOptions::DocsAndFreqsAndPositionsAndOffsets,
        _ => IndexOptions::DocsAndFreqsAndPositions,
    }
}

impl Spec {
    /// The field schema for an exact-only vector of `leaf`.
    pub(super) fn exact_vector(leaf: &Leaf) -> Self {
        Self {
            shape: Shape::ExactVector(super::exact_kind::ExactKind::of(leaf)),
            index_options: IndexOptions::None,
            points: false,
            norms: false,
            doc_values: true,
            store: false,
            vector: None,
        }
    }

    /// The field `leaf` maps.
    pub fn of(leaf: &Leaf) -> Self {
        let index = flag(leaf, "index");
        let store = flag(leaf, "store");
        let doc_values = matches!(leaf.ty(), FieldType::Wildcard)
            || (!matches!(leaf.ty(), FieldType::Text | FieldType::Knn) && flag(leaf, "doc_values"));
        let (shape, index_options, points, norms) = match leaf.ty() {
            FieldType::Text => {
                let gap = match leaf.get("position_increment_gap") {
                    Some(Value::Int(g)) if *g >= 0 => *g,
                    _ => POSITION_INCREMENT_GAP,
                };
                (
                    Shape::Text { gap },
                    if index {
                        text_options(leaf)
                    } else {
                        IndexOptions::None
                    },
                    false,
                    flag(leaf, "norms"),
                )
            }
            FieldType::Keyword => (
                Shape::Keyword,
                if index {
                    keyword_options(leaf)
                } else {
                    IndexOptions::None
                },
                false,
                flag(leaf, "norms"),
            ),
            FieldType::Boolean => (
                Shape::Bool,
                if index {
                    IndexOptions::Docs
                } else {
                    IndexOptions::None
                },
                false,
                false,
            ),
            FieldType::Date => (Shape::Date, IndexOptions::None, index, false),
            FieldType::Ip => (Shape::Ip, IndexOptions::None, index, false),
            FieldType::Knn => (Shape::Vector, IndexOptions::None, false, false),
            // A geo_point's `index` parameter has no effect: it is always indexed.
            FieldType::GeoPoint => (Shape::GeoPoint, IndexOptions::None, true, false),
            // As a geo_point's, a geo_shape's `index` has no effect.
            FieldType::GeoShape => (Shape::Triangles, IndexOptions::None, true, false),
            FieldType::RankFeature => (Shape::Feature, IndexOptions::None, false, false),
            // Its values are join terms (`Spec::join_term`), never the leaf's own.
            FieldType::Join => (Shape::Join, IndexOptions::None, false, false),
            // Its values are extraction terms (`Spec::meta_term`) under its sub-fields.
            FieldType::Percolator => (Shape::Join, IndexOptions::None, false, false),
            // An alias or a binary field adds no field of its own.
            FieldType::Alias | FieldType::Binary => (Shape::Join, IndexOptions::None, false, false),
            FieldType::Wildcard => (
                super::numbers::WILDCARD_SHAPE,
                IndexOptions::None,
                false,
                false,
            ),
            FieldType::Number(n) => {
                let shape = match n {
                    NumType::Byte | NumType::Short | NumType::Integer => Shape::Int,
                    NumType::Long => Shape::Long,
                    NumType::Float => Shape::Float,
                    NumType::Double => Shape::Double,
                    NumType::HalfFloat => Shape::HalfFloat,
                    NumType::ScaledFloat => Shape::Scaled,
                };
                (shape, IndexOptions::None, index, false)
            }
        };
        Spec {
            shape,
            index_options,
            points,
            norms,
            doc_values,
            // A geo_shape is never stored: `addStoredFields` is a no-op.
            store: store && leaf.ty() != FieldType::GeoShape,
            vector: (leaf.ty() == FieldType::Knn).then(|| VectorSpec::of(leaf)),
        }
    }

    /// A metadata field's untokenized terms: docs only, no norms.
    pub(super) fn meta_term() -> Self {
        Spec {
            shape: Shape::Keyword,
            index_options: IndexOptions::Docs,
            points: false,
            norms: false,
            doc_values: false,
            store: false,
            vector: None,
        }
    }

    /// A NUMERIC doc value alone (`NumericDocValuesField`): a percolator
    /// field's minimum.
    pub(super) fn numeric_doc_value() -> Self {
        Spec {
            shape: Shape::Numeric,
            index_options: IndexOptions::None,
            doc_values: true,
            ..Spec::meta_term()
        }
    }

    /// A join term's field: docs only, no norms, sorted doc values.
    pub(super) fn join_term() -> Self {
        Spec {
            shape: Shape::Join,
            doc_values: true,
            ..Spec::meta_term()
        }
    }

    /// Whether the field's terms are indexed.
    pub fn inverted(&self) -> bool {
        self.index_options != IndexOptions::None
    }

    /// Whether the mapper adds `_field_names` for a value
    /// (`createFieldNamesField`'s callers): text without norms; a keyword
    /// without doc values or norms; a number, date or boolean without doc
    /// values.
    pub fn field_names(&self) -> bool {
        match self.shape {
            Shape::Text { .. } => (self.inverted() || self.store) && !self.norms,
            Shape::Keyword => (self.inverted() || self.store) && !self.doc_values && !self.norms,
            Shape::Bool => !self.doc_values && (self.inverted() || self.store),
            _ => !self.doc_values && (self.points || self.store),
        }
    }

    /// Whether a value adds anything at all.
    pub fn adds_anything(&self) -> bool {
        self.inverted() || self.points || self.doc_values || self.store || self.vector.is_some()
    }

    /// The `FieldInfo` the engine registers the field `name` with as
    /// `number`. `IndexingChain` records norms only for an indexed field, so
    /// a field without postings never omits them.
    pub fn field_info(&self, name: &str, number: i32) -> FieldInfo {
        let mut info = FieldInfo::new(name, number)
            .with_index_options(self.index_options)
            .with_omit_norms(self.inverted() && !self.norms);
        if self.doc_values {
            let ty = match self.shape {
                Shape::Keyword | Shape::Ip => DocValuesType::SortedSet,
                Shape::Join => DocValuesType::Sorted,
                Shape::Triangles | Shape::ExactVector(_) | Shape::Wildcard { .. } => {
                    DocValuesType::Binary
                }
                Shape::Numeric => DocValuesType::Numeric,
                _ => DocValuesType::SortedNumeric,
            };
            let skip = if self.shape == Shape::Date && name == TIMESTAMP_FIELD {
                DocValuesSkipIndexType::Range
            } else {
                DocValuesSkipIndexType::None
            };
            info = info.with_doc_values(ty, skip, -1);
        }
        if let Shape::Wildcard { shift } = self.shape {
            info = super::numbers::wildcard_attribute(info, shift);
        }
        if let Some(v) = self.vector {
            let encoding = if v.byte {
                VectorEncoding::Byte
            } else {
                VectorEncoding::Float32
            };
            info = info.with_vectors(v.dimension, encoding, v.similarity);
        }
        if self.points {
            let bytes = match self.shape {
                Shape::HalfFloat => 2,
                Shape::Int | Shape::Float => 4,
                Shape::Ip => 16,
                _ => 8,
            };
            info = match self.shape {
                Shape::GeoPoint => info.with_points(2, 2, 4),
                Shape::Triangles => info.with_points(7, 4, 4),
                _ => info.with_points(1, 1, bytes),
            };
        }
        info
    }
}

/// The metadata fields, in the order a document adds them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MetaField {
    /// `_id`: one term and its stored bytes.
    Id,
    /// `_routing`: one term and its stored string, only on a document
    /// indexed with a custom routing value.
    Routing,
    /// `_seq_no`: a long point and numeric doc values.
    SeqNo,
    /// `_primary_term`: numeric doc values.
    PrimaryTerm,
    /// `_source`: stored bytes.
    Source,
    /// `_version`: numeric doc values.
    Version,
    /// `_field_names`: one term a field path.
    FieldNames,
    /// `_ignored`: one term and stored string a field.
    Ignored,
    /// `_nested_path`: one term on a nested object's document.
    NestedPath,
    /// `_tombstone`: numeric doc values 1 on a delete's tombstone.
    Tombstone,
    /// `__soft_deletes`: numeric doc values 1 on a replaced or deleted
    /// document, the engine's soft-deletes field.
    SoftDeletes,
    /// `_feature`: one term a `rank_feature` value, its field's full name,
    /// at the frequency that encodes the value (`FeatureField`).
    Feature,
}

impl MetaField {
    /// The field's name.
    pub fn name(self) -> &'static str {
        match self {
            MetaField::Id => "_id",
            MetaField::Routing => "_routing",
            MetaField::SeqNo => "_seq_no",
            MetaField::PrimaryTerm => "_primary_term",
            MetaField::Source => "_source",
            MetaField::Version => "_version",
            MetaField::FieldNames => "_field_names",
            MetaField::Ignored => "_ignored",
            MetaField::NestedPath => "_nested_path",
            MetaField::Tombstone => "_tombstone",
            MetaField::SoftDeletes => "__soft_deletes",
            MetaField::Feature => "_feature",
        }
    }

    /// The `FieldInfo` the engine registers it with as `number`.
    pub fn field_info(self, number: i32) -> FieldInfo {
        let info = FieldInfo::new(self.name(), number);
        let numeric = |i: FieldInfo| {
            i.with_doc_values(DocValuesType::Numeric, DocValuesSkipIndexType::None, -1)
        };
        match self {
            MetaField::Id
            | MetaField::Routing
            | MetaField::FieldNames
            | MetaField::Ignored
            | MetaField::NestedPath => info
                .with_index_options(IndexOptions::Docs)
                .with_omit_norms(true),
            MetaField::Feature => info
                .with_index_options(IndexOptions::DocsAndFreqs)
                .with_omit_norms(true),
            MetaField::SeqNo => numeric(info).with_points(1, 1, 8),
            MetaField::PrimaryTerm | MetaField::Version | MetaField::Tombstone => numeric(info),
            MetaField::SoftDeletes => numeric(info).with_soft_deletes_field(true),
            MetaField::Source => info,
        }
    }
}
