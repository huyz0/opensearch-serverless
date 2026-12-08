//! The `knn_vector` field: the k-NN plugin's mapper, for the shape this
//! writer indexes, a float vector in a Lucene HNSW graph.
//!
//! Ported from `KNNVectorFieldMapper.TypeParser`, `KNNMethodContext.parse`
//! and the Lucene engine's method validation (k-NN 3.10). The accepted
//! shape is `dimension`, an optional `data_type` of `float`, `meta`, and a
//! `method` of `hnsw` on the `lucene` engine with an optional `space_type`
//! (`l2`, `cosinesimil`, `innerproduct`) and `parameters` `m` and
//! `ef_construction`. A method with no engine, or no method at all, is the
//! plugin's default, Faiss HNSW, which is indexed as Lucene HNSW. A valid
//! mapping outside the shape (the other engines, data types, modes and
//! compression) is refused as unsupported, so a router keeps it on a Java
//! writer.

use std::fmt::Write as _;

use super::error::MappingError;
use super::json::Json;
use super::params::parse_int;
use super::types::KNN_NO_DIMENSION;

/// The most dimensions a vector may have in either engine's library.
pub const MAX_DIMENSION: i32 = 16_000;

/// `KNNConstants.SPACE_TYPE` values, in `SpaceType`'s order.
const SPACES: &[&str] = &["l2", "cosinesimil", "l1", "linf", "innerproduct", "hamming"];

/// The spaces the Lucene engine's HNSW method supports.
pub(super) const LUCENE_SPACES: &[&str] = &["l2", "cosinesimil", "innerproduct"];

/// A `method` as `KNNMethodContext` keeps it.
#[derive(Clone, Debug, PartialEq)]
pub struct KnnMethod {
    /// The engine the mapping named, lower case; `None` when it named none.
    pub engine: Option<String>,
    /// The space type, lower case: the mapping's, or after
    /// [`resolve`] the one the field uses.
    pub space: Option<String>,
    /// The method's name.
    pub name: String,
    /// `parameters` in mapping order, or `None` for an explicit `null`.
    pub params: Option<Vec<(String, Json)>>,
}

impl KnnMethod {
    /// The parameter `key` as an `int`, once validated.
    pub fn int_param(&self, key: &str) -> Option<i32> {
        let (_, v) = self.params.as_ref()?.iter().find(|(k, _)| k == key)?;
        parse_int(v).ok()
    }

    /// The method as `KNNMethodContext.toXContent` writes it: the engine,
    /// the space type, the name and the parameters in the order Java's
    /// `HashMap` holds the two this method takes.
    pub fn write_json(&self, out: &mut String) {
        self.render(out, false);
    }

    pub(super) fn write_omitted_engine(&self, out: &mut String) {
        self.render(out, true);
    }

    fn render(&self, out: &mut String, preserve_omission: bool) {
        let omitted = preserve_omission && self.engine.is_none();
        out.push('{');
        if !omitted {
            out.push_str("\"engine\":");
            super::json::write_str(out, self.engine.as_deref().unwrap_or("lucene"));
            out.push(',');
        }
        out.push_str("\"space_type\":");
        super::json::write_str(out, self.space.as_deref().unwrap_or("l2"));
        out.push_str(",\"name\":");
        super::json::write_str(out, &self.name);
        out.push_str(",\"parameters\":");
        match &self.params {
            None => out.push_str("null"),
            Some(params) => {
                out.push('{');
                let mut first = true;
                // The order Java's `HashMap` holds the keys in.
                let order: &[&str] = if omitted || self.engine.as_deref() == Some("faiss") {
                    &["ef_search", "ef_construction", "m", "encoder"]
                } else {
                    &["ef_construction", "m", "quantizer"]
                };
                for key in order {
                    if let Some((_, v)) = params.iter().find(|(k, _)| k == key) {
                        if !first {
                            out.push(',');
                        }
                        first = false;
                        super::json::write_str(out, key);
                        let _ = write!(out, ":{}", v.to_json());
                    }
                }
                out.push('}');
            }
        }
        out.push('}');
    }
}

/// Reads `dimension` as the builder's parser does.
///
/// # Errors
///
/// `IllegalArgumentException` for a value that is no `int` or is not positive.
pub fn parse_dimension(name: &str, node: &Json) -> Result<i32, MappingError> {
    let Ok(value) = parse_int(node) else {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::illegal_argument(&format!(
            "Unable to parse [dimension] from provided value [{}] for vector [{name}]",
            node.java_string()
        )));
    };
    if value <= 0 {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::illegal_argument(&format!(
            "Dimension value must be greater than 0 for vector: {name}"
        )));
    }
    Ok(value)
}

/// Reads `data_type`: `float`, `byte`, `half_float` and `binary` are indexed.
///
/// # Errors
///
/// `IllegalArgumentException` for an unknown type, or unsupported for another vector type.
pub fn parse_data_type(node: &Json) -> Result<String, MappingError> {
    let text = node.java_string();
    // Stock keeps the type as its enum and echoes a byte field's as `BYTE`.
    match text.to_ascii_lowercase().as_str() {
        "float" => Ok(text),
        "byte" => Ok("BYTE".to_owned()),
        "half_float" => Ok("HALF_FLOAT".to_owned()),
        "binary" => Ok("BINARY".to_owned()),
        _ => Err(MappingError::illegal_argument(
            "Invalid value provided for [data_type] field. Supported values are [binary,byte,float,half_float]",
        )),
    }
}

/// Reads the top-level `space_type` (`SpaceType.getSpace`).
///
/// # Errors
///
/// `IllegalArgumentException` for an unknown space.
pub fn parse_space(node: &Json) -> Result<String, MappingError> {
    let text = node.java_string();
    let lower = text.to_ascii_lowercase();
    if SPACES.contains(&lower.as_str()) {
        return Ok(lower);
    }
    // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
    Err(MappingError::illegal_argument(&format!(
        "Unable to find space: {text} . Valid values are: [{}]",
        SPACES.join(", ")
    )))
}

/// Reads a `method` object (`KNNMethodContext.parse`).
///
/// # Errors
///
/// `MapperParsingException` with the plugin's messages, or unsupported for an engine that is not Lucene.
pub fn parse_method(node: &Json) -> Result<KnnMethod, MappingError> {
    let Json::Obj(members) = node else {
        return Err(MappingError::mapper_parsing(
            "Unable to parse mapping into KNNMethodContext. Object not of type \"Map\"",
        ));
    };
    let mut method = KnnMethod {
        engine: None,
        space: None,
        name: String::new(),
        params: Some(Vec::new()),
    };
    let mut engine_null = false;
    for (key, value) in members {
        match key.as_str() {
            "engine" => match value {
                Json::Null => engine_null = true,
                Json::Str(s) => {
                    let lower = s.to_ascii_lowercase();
                    if !matches!(lower.as_str(), "lucene" | "faiss" | "nmslib" | "extended") {
                        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                        return Err(MappingError::mapper_parsing(&format!(
                            "Invalid engine: {s}"
                        )));
                    }
                    method.engine = Some(lower);
                }
                _ => {
                    return Err(MappingError::mapper_parsing("\"engine\" must be a string"));
                }
            },
            "space_type" => match value {
                Json::Str(s) => {
                    let lower = s.to_ascii_lowercase();
                    if !SPACES.contains(&lower.as_str()) {
                        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                        return Err(MappingError::mapper_parsing(&format!(
                            "Invalid space_type: {s}"
                        )));
                    }
                    method.space = Some(lower);
                }
                Json::Null => {
                    return Err(MappingError::mapper_parsing("Invalid space_type: null"));
                }
                _ => {
                    return Err(MappingError::mapper_parsing(
                        "\"space_type\" must be a string",
                    ));
                }
            },
            "name" => match value {
                Json::Str(s) => method.name.clone_from(s),
                _ => return Err(MappingError::mapper_parsing("namehas to be a string")),
            },
            "parameters" => match value {
                Json::Null => method.params = None,
                Json::Obj(m) => method.params = Some(m.clone()),
                _ => {
                    return Err(MappingError::mapper_parsing(
                        "Unable to parse parameters for main method component",
                    ));
                }
            },
            // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
            other => {
                return Err(MappingError::mapper_parsing(&format!(
                    "Invalid parameter: {other}"
                )));
            }
        }
    }
    if method.name.is_empty() {
        return Err(MappingError::mapper_parsing("name needs to be set"));
    }
    if engine_null {
        return Err(MappingError::unsupported(
            "knn_vector method with a null engine",
        ));
    }
    Ok(method)
}

/// The checks `TypeParser.parse` makes once every parameter is read, for a
/// field named `name`: resolves the method's space type, validates the
/// method against its engine, and refuses what this writer does not index.
/// Returns the method as the field keeps it.
///
/// # Errors
///
/// The plugin's exceptions, or unsupported for a valid field it does not index.
pub fn resolve(
    name: &str,
    dimension: i32,
    method: Option<&KnnMethod>,
    top_space: &str,
) -> Result<Option<KnnMethod>, MappingError> {
    let top = (top_space != "undefined").then_some(top_space);
    // No method: the plugin resolves its default, Faiss HNSW, which is
    // indexed as Lucene HNSW like a method that names it.
    let default;
    let method = if let Some(method) = method {
        method
    } else {
        default = KnnMethod {
            engine: Some("faiss".to_owned()),
            space: None,
            name: "hnsw".to_owned(),
            params: Some(Vec::new()),
        };
        &default
    };
    if let (Some(m), Some(t)) = (method.space.as_deref(), top)
        && m != t
    {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::mapper_parsing(&format!(
            "Cannot specify conflicting space types: \"[{m}]\" \"[{t}]\""
        )));
    }
    let space = method.space.as_deref().or(top).unwrap_or("l2");
    if space == "hamming" {
        return Err(MappingError::illegal_argument(
            "Space type [hamming] is not supported with [float] data type",
        ));
    }
    let mut resolved = method.clone();
    resolved.space = Some(space.to_owned());
    // Java keeps the parameters in a `HashMap`: their order means nothing.
    if let Some(params) = resolved.params.as_mut() {
        params.sort_by(|a, b| a.0.cmp(&b.0));
    }
    match method.engine.as_deref() {
        Some("lucene") => {}
        Some("extended") => {
            if !matches!(method.name.as_str(), "ivf" | "disk_hnsw")
                || !matches!(space, "l2" | "cosinesimil" | "innerproduct")
                || method
                    .params
                    .as_ref()
                    .is_none_or(|params| !extended_params_ok(&method.name, params))
            {
                return Err(MappingError::unsupported(
                    "extended k-NN requires ivf or disk_hnsw, l2, cosinesimil or innerproduct, and default parameters",
                ));
            }
            check_dimension(dimension, "extended")?;
            check_set(name, dimension)?;
            return Ok(Some(resolved));
        }
        Some("faiss") => {
            let kept = super::knn_faiss::resolve(name, dimension, method, space, resolved)?;
            return Ok(Some(kept));
        }
        Some(_) => {
            return Err(MappingError::illegal_argument(
                super::knn_faiss::NMSLIB_REFUSED,
            ));
        }
        None if method.name == "flat" => {
            return Err(MappingError::unsupported("knn_vector flat method"));
        }
        // No engine: the plugin resolves Faiss.
        None => {
            let kept = super::knn_faiss::resolve(name, dimension, method, space, resolved)?;
            return Ok(Some(kept));
        }
    }
    match method.name.as_str() {
        "hnsw" => {}
        "flat" => {
            return Err(MappingError::illegal_argument(
                "[flat] method does not support [engine] parameter",
            ));
        }
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        other => {
            return Err(MappingError::illegal_argument(&format!(
                "Invalid method name: {other}"
            )));
        }
    }
    if !LUCENE_SPACES.contains(&space) {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::validation(&format!(
            "Validation Failed: 1: \"hnsw\" with \"lucene\" configuration does not support space type: \"{space}\".;"
        )));
    }
    if let Some(params) = &method.params {
        for (key, value) in params {
            if key == "encoder" {
                // The Lucene scalar quantizer is another segment format.
                return Err(MappingError::unsupported("knn_vector lucene encoder"));
            }
            if !matches!(key.as_str(), "m" | "ef_construction") {
                // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
                return Err(MappingError::validation(&format!(
                    "Validation Failed: 1: Unknown parameter '{key}' found;"
                )));
            }
            check_int_param(key, value)?;
        }
    }
    check_dimension(dimension, "lucene")?;
    check_set(name, dimension)?;
    Ok(Some(resolved))
}

pub(super) fn check_int_param(key: &str, value: &Json) -> Result<(), MappingError> {
    let integer = match value {
        Json::Num(t) => super::json::is_integral(t) && t.parse::<i32>().is_ok(),
        Json::Null => {
            return Err(MappingError::unsupported(
                "knn_vector null method parameter",
            ));
        }
        _ => false,
    };
    if !integer {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::validation(&format!(
            "Validation Failed: 1: value is not an instance of Integer for Integer parameter [{key}].;"
        )));
    }
    if parse_int(value).is_ok_and(|v| v > 0) {
        return Ok(());
    }
    // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
    Err(MappingError::validation(&format!(
        "Validation Failed: 1: parameter validation failed for Integer parameter [{key}].;"
    )))
}

pub(super) fn check_dimension(dimension: i32, engine: &str) -> Result<(), MappingError> {
    if dimension > MAX_DIMENSION {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::validation(&format!(
            "Validation Failed: 1: Dimension value cannot be greater than {MAX_DIMENSION} for vector with engine: {engine};"
        )));
    }
    Ok(())
}

pub(super) fn check_set(name: &str, dimension: i32) -> Result<(), MappingError> {
    if dimension == KNN_NO_DIMENSION {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::illegal_argument(&format!(
            "Dimension value missing for vector: {name}"
        )));
    }
    Ok(())
}

use super::{FieldType, Leaf, Mapping, ParseOptions, Value};

pub(super) fn is_native_ann(leaf: &Leaf) -> bool {
    leaf.ty() == FieldType::Knn
        && matches!(leaf.get("method"), Some(Value::Method(m)) if m.engine.as_deref() == Some("extended"))
}

pub(super) fn native_ann_template_error() -> MappingError {
    MappingError::illegal_argument(
        "native ANN fields must be defined in properties, outside dynamic templates",
    )
}

impl Mapping {
    /// Applies the index's vector mode. Exact-only vectors always use doc
    /// values; ANN methods and models require `index.knn=true`.
    pub(super) fn apply_knn_mode(
        &mut self,
        options: ParseOptions,
        stored: bool,
        previous: Option<&Mapping>,
    ) -> Result<(), MappingError> {
        for (name, leaf) in self.leaves() {
            if leaf.ty() == FieldType::Knn {
                super::knn_quantization::check_quantization_params(&name, leaf)?;
            }
        }
        if options.knn == Some(false) {
            return super::knn_exact::apply(&mut self.root, previous.map(|p| &p.root));
        }
        for (name, leaf) in self.leaves() {
            if leaf.ty() != FieldType::Knn {
                continue;
            }
            let has_model = leaf.get("model_id").and_then(Value::text).is_some();
            if options.knn.is_none() {
                // ALLOC: error path; a name bounded by the mapping.
                return Err(MappingError::unsupported(&format!(
                    "field type [knn_vector] on field [{name}]"
                )));
            }
            if !stored && leaf.get("doc_values").is_some_and(Value::flag) {
                // ALLOC: error path; a name bounded by the mapping.
                return Err(MappingError::unsupported(&format!(
                    "[doc_values] on field [{name}]"
                )));
            }
            if is_native_ann(leaf)
                && matches!(leaf.get("data_type"), Some(Value::Str(kind)) if kind == "BYTE")
            {
                return Err(MappingError::unsupported(
                    "extended k-NN requires float vectors",
                ));
            }
            if has_model && !options.knn_models {
                // ALLOC: error path; a name bounded by the mapping.
                return Err(MappingError::unsupported(&format!(
                    "knn_vector [{name}] with a model_id"
                )));
            }
        }
        Ok(())
    }
}

/// Whether an extended method's parameters are the ones it takes: none for
/// `ivf`, and for `disk_hnsw` at most `quantizer` set to `bbq`, `nibble` or `int7`.
fn extended_params_ok(name: &str, params: &[(String, Json)]) -> bool {
    match params {
        [] => true,
        [(key, Json::Str(value))] => {
            name == "disk_hnsw"
                && key == "quantizer"
                && matches!(value.as_str(), "bbq" | "nibble" | "int7")
        }
        _ => false,
    }
}
