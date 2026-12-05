//! What a [`FieldType`] is called when a refusal names it, the `knn_vector` field's space, and
//! the `join` field's relations.

use crate::dsl::tokens::{Kind, Parser};
use crate::mapping::{Fetch, Field, FieldType, MAX_FIELDS};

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
            ("text", None) => FieldType::Text,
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
}

impl Engine {
    /// The name the plugin's messages give the engine (`KNNEngine.name()`).
    pub fn name(self) -> &'static str {
        match self {
            Engine::Lucene => "LUCENE",
            Engine::Faiss => "FAISS",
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
    /// Whether stored metadata names Lucene HNSW with plain float storage.
    /// The historical unnamed-engine enum default is preserved separately.
    pub controls_qualified: bool,
    /// Explicit mapping-level HNSW search depth, when the method names it.
    pub ef_search: Option<usize>,
}

impl KnnField {
    /// The field with its `data_type` byte or float.
    #[must_use]
    pub fn with_byte(mut self, byte: bool) -> Self {
        self.byte = byte;
        self.controls_qualified &= !byte;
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
            engine: if engine == Some("faiss") {
                Engine::Faiss
            } else {
                Engine::Lucene
            },
            byte: false,
            controls_qualified: engine == Some("lucene"),
            ef_search: None,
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
