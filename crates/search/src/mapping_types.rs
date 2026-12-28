//! What a [`FieldType`] is called when a refusal names it, the `knn_vector` field's space, and
//! the `join` field's relations.

use crate::dsl::tokens::{Kind, Parser};
use crate::mapping::{Fetch, Field, MAX_FIELDS};

/// How a field is searched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldType {
    /// `text`, analysed with the standard analyzer.
    Text,
    /// `keyword`, without a normalizer.
    Keyword,
    /// `byte`, `short` or `integer`: `IntPoint`s and sorted numeric doc
    /// values. The bounds are the type's range.
    Int {
        /// The type's name.
        name: &'static str,
        /// The smallest value.
        min: i64,
        /// The largest value.
        max: i64,
    },
    /// `long`: `LongPoint`s and sorted numeric doc values.
    Long,
    /// `date` in the default format (`strict_date_optional_time||epoch_millis`),
    /// as epoch milliseconds in `LongPoint`s and sorted numeric doc values.
    Date,
    /// `float`: `FloatPoint`s and doc values of the sortable int.
    Float,
    /// `double`: `DoublePoint`s and doc values of the sortable long.
    Double,
    /// `half_float`: 2-byte `HalfFloatPoint`s and doc values of the sortable short.
    HalfFloat,
    /// `scaled_float`: `LongPoint`s and doc values of `Math.round(value * scaling_factor)`;
    /// holds the bits of the factor.
    Scaled(u64),
    /// `geo_point`: `LatLonPoint`s and sorted numeric doc values of the packed point.
    GeoPoint,
    /// `ip`: 16-byte `InetAddressPoint`s and sorted-set doc values of the same
    /// bytes (`oss_doc::ip`).
    Ip,
    /// `boolean`: the terms `T` and `F`, and sorted numeric doc values of 1 and 0.
    Boolean,
    /// `wildcard`: one value a document, as a binary doc value in the trigram
    /// block format, searched by pattern.
    Wildcard,
    /// A type, or an option, this reader does not search yet.
    Unsupported(String),
}

impl FieldType {
    /// How a refusal names a type this reader does not serve in some place
    /// yet, as it names an [`FieldType::Unsupported`] one.
    pub fn refusal_name(&self) -> &str {
        match self {
            FieldType::Float => "a [float] field",
            FieldType::Double => "a [double] field",
            FieldType::HalfFloat => "a [half_float] field",
            FieldType::Scaled(_) => "a [scaled_float] field",
            FieldType::GeoPoint => "a [geo_point] field",
            FieldType::Ip => "an [ip] field",
            FieldType::Boolean => "a [boolean] field",
            FieldType::Wildcard => "a [wildcard] field",
            FieldType::Unsupported(what) => what,
            FieldType::Text => "a [text] field",
            FieldType::Keyword => "a [keyword] field",
            FieldType::Int { name, .. } => name,
            FieldType::Long => "a [long] field",
            FieldType::Date => "a [date] field",
        }
    }
}

/// The type name OpenSearch's messages give a field type.
pub(crate) fn type_name(ty: &FieldType) -> &str {
    match ty {
        FieldType::Text => "text",
        FieldType::Keyword => "keyword",
        FieldType::Int { name, .. } => name,
        FieldType::Long => "long",
        FieldType::Date => "date",
        FieldType::Float => "float",
        FieldType::Double => "double",
        FieldType::HalfFloat => "half_float",
        FieldType::Scaled(_) => "scaled_float",
        FieldType::GeoPoint => "geo_point",
        FieldType::Ip => "ip",
        FieldType::Boolean => "boolean",
        FieldType::Wildcard => "wildcard",
        FieldType::Unsupported(what) => what,
    }
}

impl FieldType {
    /// The `scaling_factor` of a `scaled_float` field.
    pub fn scaling_factor(&self) -> Option<f64> {
        match self {
            FieldType::Scaled(bits) => Some(f64::from_bits(*bits)),
            _ => None,
        }
    }
}

impl FieldType {
    /// The type a mapping's `type` names, with the first option set that
    /// this reader does not search (`normalizer`, `format`, an analyzer)
    /// and a `scaled_float`'s `scaling_factor`.
    pub(crate) fn of(ty: &str, options: Option<&str>, scaling: Option<f64>) -> Self {
        match (ty, options) {
            (other, Some(option)) => {
                // ALLOC: one description a field this reader does not search.
                FieldType::Unsupported(format!("a [{other}] field with [{option}]"))
            }
            ("text" | "match_only_text", None) => FieldType::Text,
            ("constant_keyword", None) => FieldType::Keyword,
            ("keyword", None) => FieldType::Keyword,
            ("byte", None) => FieldType::Int {
                name: "byte",
                min: i64::from(i8::MIN),
                max: i64::from(i8::MAX),
            },
            ("short", None) => FieldType::Int {
                name: "short",
                min: i64::from(i16::MIN),
                max: i64::from(i16::MAX),
            },
            ("integer", None) => FieldType::Int {
                name: "integer",
                min: i64::from(i32::MIN),
                max: i64::from(i32::MAX),
            },
            ("long", None) => FieldType::Long,
            ("date", None) => FieldType::Date,
            ("float", None) => FieldType::Float,
            ("double", None) => FieldType::Double,
            ("half_float", None) => FieldType::HalfFloat,
            ("geo_point", None) => FieldType::GeoPoint,
            ("ip", None) => FieldType::Ip,
            ("boolean", None) => FieldType::Boolean,
            ("wildcard", None) => FieldType::Wildcard,
            // `JoinFieldType` and `ParentIdFieldType` are untokenized string fields.
            ("join", None) => FieldType::Keyword,
            ("scaled_float", None) if scaling.is_some_and(|f| f.is_finite() && f > 0.0) => {
                FieldType::Scaled(scaling.unwrap_or(1.0).to_bits())
            }
            // ALLOC: one description a field this reader does not search.
            (other, None) => FieldType::Unsupported(format!("a [{other}] field")),
        }
    }
}

/// The space a `knn_vector` field scores in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    /// `l2`, the default.
    L2,
    /// `cosinesimil`.
    CosineSimil,
    /// `innerproduct`.
    InnerProduct,
}

impl Space {
    /// The name the plugin's messages give the space (`SpaceType.name()`).
    pub fn name(self) -> &'static str {
        match self {
            Space::L2 => "L2",
            Space::CosineSimil => "COSINESIMIL",
            Space::InnerProduct => "INNER_PRODUCT",
        }
    }
}

/// The engine a `knn_vector` field's method names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// `lucene`, which is also what a method that names none means.
    Lucene,
    /// `faiss`.
    Faiss,
    /// An explicit lucene-rust native ANN method.
    Extended,
}

impl Engine {
    /// The name the plugin's messages give the engine (`KNNEngine.name()`).
    pub fn name(self) -> &'static str {
        match self {
            Engine::Lucene => "LUCENE",
            Engine::Faiss => "FAISS",
            Engine::Extended => "EXTENDED",
        }
    }
}

/// What the `knn` query reads of a `knn_vector` field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KnnField {
    /// The vectors' length.
    pub dimension: u32,
    /// The space the field's `space_type` names.
    pub space: Space,
    /// The engine the field's method names.
    pub engine: Engine,
    /// Whether the vectors are bytes (`data_type: byte`), not floats.
    pub byte: bool,
    /// Whether the vectors are half floats (`data_type: half_float`).
    pub half_float: bool,
    /// Whether the vectors are bit vectors (`data_type: binary`); `dimension` counts bits.
    pub binary: bool,
    /// Whether the extended method is Disk HNSW.
    pub disk_hnsw: bool,
    /// Whether the index stores the values without an ANN graph.
    pub exact_only: bool,
    /// Whether the stored method is plain float Lucene HNSW for rescoring.
    pub supports_rescore: bool,
}

impl KnnField {
    /// The field with its `data_type` half float or not.
    #[must_use]
    pub fn with_half_float(mut self, half_float: bool) -> Self {
        self.half_float = half_float;
        self
    }

    /// The field with its `data_type` binary or not: its vectors are then bytes of eight bits.
    #[must_use]
    pub fn with_binary(mut self, binary: bool) -> Self {
        self.binary = binary;
        self.byte |= binary;
        self
    }

    /// The field with its `data_type` byte or float.
    #[must_use]
    pub fn with_byte(mut self, byte: bool) -> Self {
        self.byte = byte;
        self
    }

    /// The field a mapping's `space_type` and method `engine` name; an
    /// unnamed or unknown space is `l2` and an unnamed engine `lucene`.
    pub fn named(dimension: u32, space: Option<&str>, engine: Option<&str>) -> Self {
        KnnField {
            dimension,
            space: match space {
                Some("cosinesimil") => Space::CosineSimil,
                Some("innerproduct") => Space::InnerProduct,
                _ => Space::L2,
            },
            engine: match engine {
                Some("faiss") => Engine::Faiss,
                Some("extended") => Engine::Extended,
                _ => Engine::Lucene,
            },
            byte: false,
            half_float: false,
            binary: false,
            disk_hnsw: false,
            exact_only: false,
            supports_rescore: false,
        }
    }
}

/// A `join` field (`ParentJoinFieldMapper`): its name, and each parent
/// relation with its children.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Join {
    /// The field's name.
    pub field: String,
    /// Each parent with its children.
    pub relations: Vec<(String, Vec<String>)>,
}

impl Join {
    /// The parent of the child relation `child` (`getParentIdFieldMapper(child, false)`).
    pub fn parent_of(&self, child: &str) -> Option<&str> {
        self.relations
            .iter()
            .find(|(_, children)| children.iter().any(|c| c == child))
            .map(|(p, _)| p.as_str())
    }

    /// The field a parent's children join on: `<field>#<parent>`.
    pub fn parent_id_field(&self, parent: &str) -> String {
        // ALLOC: one name a query.
        format!("{}#{parent}", self.field)
    }
}

/// A join field's `relations`, as the writer keeps them: on the object's
/// start, reads to its end. Each parent names one child or an array.
pub(crate) fn read_relations(p: &mut Parser<'_>) -> Vec<(String, Vec<String>)> {
    // ALLOC: none until a relation is read; one entry a parent, bounded by the recorded mapping.
    let mut out = Vec::new();
    while let Some(Kind::FieldName) = p.next_token() {
        // ALLOC: as above.
        let parent = p.text().to_owned();
        // ALLOC: one name a child, as above.
        let mut children = Vec::new();
        match p.next_token() {
            Some(Kind::String) => children.push(p.text().to_owned()),
            Some(Kind::StartArray) => {
                while p.next_token() == Some(Kind::String) {
                    // ALLOC: as above.
                    children.push(p.text().to_owned());
                }
            }
            _ => p.skip_children(),
        }
        out.push((parent, children));
    }
    out
}

/// The join field `name`'s parent-id fields, searched as untokenized
/// strings with doc values, and the field itself.
pub(crate) fn join_fields(
    name: &str,
    relations: Vec<(String, Vec<String>)>,
) -> (Vec<(String, Field)>, Join) {
    let fields = relations
        .iter()
        .take(MAX_FIELDS)
        .map(|(parent, _)| {
            let field = Field {
                ty: FieldType::Keyword,
                analyzer: None,
                search_analyzer: None,
                quote_analyzer: None,
                normalizer: None,
                indexed: true,
                doc_values: true,
                knn: None,
                rank_feature: None,
                fetch: Fetch {
                    unserved: Some("join"),
                    ..Fetch::default()
                },
            };
            // ALLOC: one name a parent relation, bounded by the recorded mapping.
            (format!("{name}#{parent}"), field)
        })
        // ALLOC: one entry a parent relation, as above.
        .collect();
    let join = Join {
        // ALLOC: one name a mapping.
        field: name.to_owned(),
        relations,
    };
    (fields, join)
}
