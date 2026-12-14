//! Leaf fields: the types this writer indexes, their parameters, and how a
//! field is read from a mapping, written back and merged.
//!
//! Ported from `TextFieldMapper`, `KeywordFieldMapper`, `NumberFieldMapper`,
//! `DateFieldMapper` and `BooleanFieldMapper` (server, OpenSearch 3.10), each
//! through `ParametrizedFieldMapper`. Every parameter those mappers take is
//! read; one this writer does not index differently yet (a similarity, a
//! normalizer, term vectors) is refused as unsupported when it is set away
//! from its default, so such an index stays with a Java writer.

use super::error::MappingError;
use super::json::{Json, java_cmp};
use super::numbers::NumType;
use super::params::{Default as D, Kind, Value};
pub use super::types::FieldType;
use super::types::{
    DEFAULT_DATE_FORMAT, DEPRECATED_PARAMS, OTHER_TYPES, POSITION_INCREMENT_GAP_USE_ANALYZER,
};

/// The mapping name of the text type that keeps only document ids in Lucene.
pub const MATCH_ONLY_TEXT: &str = "match_only_text";

/// The mapping name of the keyword type whose value is in the mapping.
pub const CONSTANT_KEYWORD: &str = "constant_keyword";

/// A leaf field: its type, every parameter's value and its multi-fields.
#[derive(Clone, Debug)]
pub struct Leaf {
    pub(super) ty: FieldType,
    pub(super) stored_engine_omitted: bool,
    /// Mapped as `match_only_text`: indexed and searched as `text`.
    pub(super) match_only: bool,
    /// The value of a `constant_keyword` field.
    pub(super) constant: Option<String>,
    pub(super) values: Vec<Value>,
    /// Multi-fields by simple name, sorted.
    pub(super) fields: Vec<(String, Leaf)>,
    /// The fields a value is copied into (`copy_to`), as full names.
    pub(super) copy_to: Vec<String>,
}

impl Leaf {
    /// A field of `ty` with every parameter at its default.
    pub fn new(ty: FieldType) -> Self {
        let defs = ty.defs();
        // ALLOC: one value a parameter, at most 17.
        let mut values: Vec<Value> = Vec::with_capacity(defs.len());
        for def in defs {
            let v = match def.default {
                D::Same(i) => values.get(i).cloned().unwrap_or(Value::Null),
                d => fixed_default(d, def.kind),
            };
            values.push(v);
        }
        Self {
            ty,
            stored_engine_omitted: false,
            match_only: false,
            constant: None,
            values,
            // ALLOC: none until a multi-field is added.
            fields: Vec::new(),
            // ALLOC: none until a `copy_to` is set.
            copy_to: Vec::new(),
        }
    }

    /// The fields a value is copied into, as full names.
    pub fn copy_to(&self) -> &[String] {
        &self.copy_to
    }

    /// Marks the leaf as the mapping type `type_name` names (`match_only_text`
    /// is a text field here, echoed under its own name).
    #[must_use]
    pub fn named(mut self, type_name: &str) -> Self {
        self.match_only = type_name == MATCH_ONLY_TEXT;
        self
    }

    /// The type name the mapping shows for this field.
    pub fn type_name(&self) -> &'static str {
        if self.constant.is_some() {
            CONSTANT_KEYWORD
        } else if self.match_only {
            MATCH_ONLY_TEXT
        } else {
            self.ty.name()
        }
    }

    /// The field's type.
    pub fn ty(&self) -> FieldType {
        self.ty
    }

    /// Whether this field uses binary vector values given the index's
    /// `index.knn` setting. An older graph field on a disabled index lacks
    /// the canonical `doc_values: true` from exact-only admission.
    pub fn uses_exact_knn_values(&self, index_knn: bool) -> bool {
        !index_knn
            && self.ty == FieldType::Knn
            && self.get("doc_values").is_some_and(Value::flag)
            && !matches!(self.get("method"), Some(Value::Method(_)))
            && self.get("model_id").and_then(Value::text).is_none()
    }

    /// A parameter's value, by name.
    pub fn get(&self, name: &str) -> Option<&Value> {
        let i = self.ty.defs().iter().position(|d| d.name == name)?;
        self.values.get(i)
    }

    /// Sets a parameter, by name; for building dynamic fields.
    pub fn set(&mut self, name: &str, value: Value) {
        if let Some(i) = self.ty.defs().iter().position(|d| d.name == name)
            && let Some(slot) = self.values.get_mut(i)
        {
            *slot = value;
        }
    }

    /// The multi-fields, by simple name, sorted.
    pub fn multi_fields(&self) -> &[(String, Leaf)] {
        &self.fields
    }

    /// Adds a multi-field; for building dynamic fields.
    pub fn add_multi_field(&mut self, name: &str, leaf: Leaf) {
        // ALLOC: one name; mapping-update path.
        self.fields.push((name.to_owned(), leaf));
        self.fields.sort_by(|a, b| java_cmp(&a.0, &b.0));
    }

    /// The default of parameter `i`, given the values of the others.
    fn default_of(&self, i: usize) -> Value {
        let defs = self.ty.defs();
        match defs.get(i).map(|d| d.default) {
            Some(D::Same(j)) => self.values.get(j).cloned().unwrap_or(Value::Null),
            Some(d) => fixed_default(d, defs.get(i).map_or(Kind::Str, |d| d.kind)),
            None => Value::Null,
        }
    }

    /// Whether parameter `i` differs from its default (`isConfigured`).
    pub(super) fn configured(&self, i: usize) -> bool {
        self.values.get(i).is_some_and(|v| *v != self.default_of(i))
    }

    /// Reads a field of `ty` named `name` from its mapping object.
    ///
    /// # Errors
    ///
    /// OpenSearch's `MapperParsingException` and `IllegalArgumentException`
    /// messages, or [`MappingError::unsupported`].
    pub fn parse_typed(
        name: &str,
        type_name: &str,
        ty: FieldType,
        node: &[(String, Json)],
        multi: bool,
    ) -> Result<Self, MappingError> {
        if type_name == CONSTANT_KEYWORD {
            return Self::parse_constant(name, node, multi);
        }
        Ok(Self::parse(name, ty, node, multi)?.named(type_name))
    }

    /// Reads a leaf of the type `ty`.
    ///
    /// # Errors
    ///
    /// As [`Leaf::parse_typed`].
    pub fn parse(
        name: &str,
        ty: FieldType,
        node: &[(String, Json)],
        multi: bool,
    ) -> Result<Self, MappingError> {
        if ty == FieldType::Join {
            return super::join::parse(name, node);
        }
        let mut leaf = Leaf::new(ty);
        let defs = ty.defs();
        // Which parameters the mapping set: at most 17, one bit each.
        let mut set: u32 = 0;
        let mut unknown: Vec<(String, Json)> = Vec::new();
        // ALLOC: mapping parse path; one reference a parameter of the field.
        let mut ordered: Vec<&(String, Json)> = node.iter().collect();
        ordered.sort_by_key(|(key, _)| super::geo::pass(ty, key));
        for (key, value) in ordered {
            if key == "type" {
                continue;
            }
            super::geo::legacy_shape(ty, name, key)?;
            super::geo::check_null(ty, key, value)?;
            if key == "fields" {
                leaf.parse_multi_fields(name, value, multi)?;
                continue;
            }
            if key == "copy_to" {
                leaf.copy_to = super::copy_to::parse(name, value, multi)?;
                continue;
            }
            let Some(i) = defs.iter().position(|d| d.name == key) else {
                if DEPRECATED_PARAMS.contains(&key.as_str()) {
                    continue;
                }
                if matches!(ty, FieldType::GeoPoint | FieldType::GeoShape) {
                    // ALLOC: mapping parse path; bounded by the mapping text (MAX_MAPPING_BYTES).
                    unknown.push((key.clone(), value.clone()));
                    continue;
                }
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::mapper_parsing(&format!(
                    "unknown parameter [{key}] on mapper [{name}] of type [{}]",
                    ty.name()
                )));
            };
            let Some(def) = defs.get(i) else { continue };
            let parsed = super::geo::parameter(name, ty, def, key, value)?;
            if let Some(slot) = leaf.values.get_mut(i) {
                *slot = parsed;
            }
            set |= 1u32
                .checked_shl(u32::try_from(i).unwrap_or(31))
                .unwrap_or(0);
        }
        leaf.follow_unset(set);
        if !unknown.is_empty() {
            return Err(super::geo::unsupported_parameters(name, &unknown));
        }
        leaf.validate(name)?;
        if ty == FieldType::Knn {
            leaf.resolve_knn(name)?;
        }
        Ok(leaf)
    }

    /// The checks the k-NN plugin's `TypeParser` makes after reading the
    /// parameters, and the method it keeps: see [`super::knn::resolve`].
    fn resolve_knn(&mut self, name: &str) -> Result<(), MappingError> {
        if self.get("model_id").and_then(Value::text).is_some() {
            return self.check_model_field(name);
        }
        let dimension = match self.get("dimension") {
            Some(Value::Int(d)) => *d,
            _ => super::types::KNN_NO_DIMENSION,
        };
        let method = match self.get("method") {
            Some(Value::Method(m)) => Some(super::knn::KnnMethod::clone(m)),
            _ => None,
        };
        let top = self
            .get("space_type")
            .and_then(Value::text)
            .unwrap_or("undefined");
        let resolved = if matches!(self.get("data_type"), Some(Value::Str(t)) if t == "BINARY") {
            super::knn_binary::resolve(name, dimension, method.as_ref(), top)?
        } else {
            super::knn::resolve(name, dimension, method.as_ref(), top)?
        };
        // A field with no method keeps the mapping as written: the default is
        // applied where the field is indexed, not written back.
        if let (Some(m), Some(i), true) = (
            resolved,
            self.ty.defs().iter().position(|d| d.name == "method"),
            method.is_some(),
        ) && let Some(slot) = self.values.get_mut(i)
        {
            *slot = Value::Method(Box::new(m));
        }
        Ok(())
    }

    /// The checks `TypeParser.parse` makes on a field that names a model: it
    /// takes neither a method nor a dimension, both of which the model
    /// holds. A valid one is refused as unsupported by a caller that does not
    /// serve models ([`super::ParseOptions::knn_models`]).
    fn check_model_field(&self, name: &str) -> Result<(), MappingError> {
        if matches!(self.get("method"), Some(Value::Method(_))) {
            return Err(MappingError::illegal_argument(&format!(
                "Method and model can not be both specified in the mapping: {name}"
            )));
        }
        if !matches!(
            self.get("dimension"),
            Some(Value::Int(d)) if *d == super::types::KNN_NO_DIMENSION
        ) {
            return Err(MappingError::illegal_argument(&format!(
                "Cannot specify both a modelId and dimension in the mapping: {name}"
            )));
        }
        Ok(())
    }

    /// A parameter defaulting to another's (`search_analyzer` to
    /// `analyzer`) takes that one's value when the mapping left it unset.
    fn follow_unset(&mut self, set: u32) {
        for (i, def) in self.ty.defs().iter().enumerate() {
            let was_set = set
                & 1u32
                    .checked_shl(u32::try_from(i).unwrap_or(31))
                    .unwrap_or(0)
                != 0;
            if let (D::Same(j), false) = (def.default, was_set)
                && let Some(v) = self.values.get(j).cloned()
                && let Some(slot) = self.values.get_mut(i)
            {
                *slot = v;
            }
        }
    }

    fn parse_multi_fields(
        &mut self,
        name: &str,
        node: &Json,
        multi: bool,
    ) -> Result<(), MappingError> {
        let members = match node {
            Json::Obj(m) => m.as_slice(),
            Json::Arr(a) if a.is_empty() => &[],
            other => {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::mapper_parsing(&format!(
                    "expected map for property [fields] on field [{}] or [fields] but got a class {}.{}",
                    other.java_string(),
                    super::params::java_package(other),
                    super::params::java_class(other)
                )));
            }
        };
        if multi && !members.is_empty() {
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            return Err(MappingError::unsupported(&format!(
                "multi-fields within the multi-field [{name}]"
            )));
        }
        for (sub, value) in members {
            if sub.contains('.') {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::mapper_parsing(&format!(
                    "Field name [{sub}] which is a multi field of [{name}] cannot contain '.'"
                )));
            }
            let Json::Obj(sub_node) = value else {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::mapper_parsing(&format!(
                    "illegal field [{sub}], only fields can be specified inside fields"
                )));
            };
            let ty_name = match value.get("type") {
                Some(t) => t.java_string(),
                None => {
                    // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                    return Err(MappingError::mapper_parsing(&format!(
                        "no type specified for property [{sub}]"
                    )));
                }
            };
            if matches!(ty_name.as_str(), "object" | "nested" | "alias") {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::mapper_parsing(&format!(
                    "Type [{ty_name}] cannot be used in multi field"
                )));
            }
            let ty = resolve_type(&ty_name, sub, "no handler for type")?;
            let leaf = Leaf::parse_typed(sub, &ty_name, ty, sub_node, true)?;
            if super::knn::is_native_ann(&leaf) {
                return Err(MappingError::illegal_argument(
                    "native ANN fields must be defined in properties, outside multi-fields",
                ));
            }
            self.fields.retain(|(n, _)| n != sub);
            // ALLOC: one name a multi-field; mapping parse path.
            self.fields.push((sub.clone(), leaf));
        }
        self.fields.sort_by(|a, b| java_cmp(&a.0, &b.0));
        Ok(())
    }

    /// The checks the Java's `build` makes, and the parameters this writer
    /// does not index yet.
    fn validate(&self, name: &str) -> Result<(), MappingError> {
        if name.is_empty() {
            return Err(MappingError::illegal_argument(
                "name cannot be empty string",
            ));
        }
        for (i, def) in self.ty.defs().iter().enumerate() {
            if def.only_default && self.configured(i) {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::unsupported(&format!(
                    "[{}] on field [{name}]",
                    def.name
                )));
            }
        }
        if self.ty == FieldType::Number(NumType::ScaledFloat)
            && !matches!(self.get("scaling_factor"), Some(Value::Double(_)))
        {
            return Err(MappingError::illegal_argument(
                "Field [scaling_factor] is required",
            ));
        }
        match self.ty {
            FieldType::Text => {
                let gap = self.get("position_increment_gap");
                let options = self
                    .get("index_options")
                    .and_then(Value::text)
                    .unwrap_or("positions");
                if gap != Some(&Value::Int(POSITION_INCREMENT_GAP_USE_ANALYZER))
                    && matches!(options, "docs" | "freqs")
                    && self.get("index").is_some_and(Value::flag)
                {
                    // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                    return Err(MappingError::illegal_argument(&format!(
                        "Cannot set position_increment_gap on field [{name}] without positions enabled"
                    )));
                }
                for analyzer in ["analyzer", "search_analyzer", "search_quote_analyzer"] {
                    let a = self
                        .get(analyzer)
                        .and_then(Value::text)
                        .unwrap_or("default");
                    // A pin's name is admitted here by its form; `Mapping::parse_with`
                    // refuses it to a caller whose index does not pin analyzers.
                    // A name that is neither is an analyzer the index defines
                    // in `index.analysis`; the caller checks it against them.
                    if a.is_empty()
                        || (a.starts_with(oss_ext::pin::NAME_PREFIX)
                            && !oss_ext::pin::is_pin_name(a))
                    {
                        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                        return Err(MappingError::unsupported(&format!(
                            "analyzer [{a}] on field [{name}]"
                        )));
                    }
                }
                self.check_builtin_analyzers(name)?;
            }
            FieldType::Alias => self.check_alias_path(name)?,
            FieldType::Date => {
                let format = self
                    .get("format")
                    .and_then(Value::text)
                    .unwrap_or(DEFAULT_DATE_FORMAT);
                if super::dates::Formats::parse(format).is_none() {
                    // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                    return Err(MappingError::unsupported(&format!(
                        "date format [{format}] on field [{name}]"
                    )));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// The type a mapping names, as `parserContext.typeParser(type)` finds it.
pub fn resolve_type(name: &str, field: &str, no_handler: &str) -> Result<FieldType, MappingError> {
    if name == MATCH_ONLY_TEXT {
        return Ok(FieldType::Text);
    }
    if name == CONSTANT_KEYWORD {
        return Ok(FieldType::Keyword);
    }
    match FieldType::from_name(name) {
        Some(t) => Ok(t),
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        None if OTHER_TYPES.contains(&name) => Err(MappingError::unsupported(&format!(
            "field type [{name}] on field [{field}]"
        ))),
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        None => Err(MappingError::mapper_parsing(&format!(
            "{no_handler} [{name}] declared on field [{field}]"
        ))),
    }
}

fn fixed_default(d: D, kind: Kind) -> Value {
    match d {
        D::Null => Value::Null,
        D::Bool(b) if kind == Kind::Explicit => Value::Explicit(b, false),
        D::Bool(b) => Value::Bool(b),
        D::Int(i) => Value::Int(i),
        D::Float(f) => Value::Float(f),
        // ALLOC: a parameter's default text; once a parameter a field.
        D::Str(s) => Value::Str(s.to_owned()),
        // ALLOC: none; an empty map.
        D::Empty if kind == Kind::Relations => Value::Relations(Vec::new()),
        // ALLOC: none; an empty map.
        D::Empty => Value::Meta(Vec::new()),
        D::Same(_) => Value::Null,
    }
}
