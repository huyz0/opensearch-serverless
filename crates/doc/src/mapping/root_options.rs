//! The root options of a mapping that are not fields: `_routing`,
//! `date_detection`, `numeric_detection` and `dynamic_templates`.

use super::error::MappingError;
use super::json::Json;
use super::params::{named_bool, parse_bool};
use super::templates::Template;

/// `dynamic_templates`: an array of `{"name": {...}}`.
pub(super) fn parse_templates(value: &Json) -> Result<Vec<Template>, MappingError> {
    let Json::Arr(entries) = value else {
        return Err(MappingError::mapper_parsing(
            "Dynamic template syntax error. An array of named objects is expected.",
        ));
    };
    // ALLOC: mapping parse path; one template an entry, bounded by the mapping text.
    entries.iter().map(Template::parse).collect()
}

pub(super) fn root_bool(key: &str, value: &Json) -> Result<bool, MappingError> {
    named_bool(key, value)
}

/// `_meta`: an object, kept as written.
pub(super) fn root_meta(value: &Json) -> Result<Json, MappingError> {
    match value {
        Json::Obj(_) => Ok(value.clone()),
        // ALLOC: error path only.
        other => Err(MappingError::mapper_parsing(&format!(
            "[_meta] must be an object, got {} instead",
            other.to_json()
        ))),
    }
}

/// `_routing`: `{"required": <bool>}`.
pub(super) fn routing(value: &Json) -> Result<bool, MappingError> {
    let Json::Obj(members) = value else {
        return Err(MappingError::illegal_argument(
            "[_parent] must be an object containing [type]",
        ));
    };
    let mut required = false;
    // ALLOC: error path only.
    let mut rest = Vec::new();
    for (k, v) in members {
        match k.as_str() {
            "required" => required = parse_bool(v)?,
            "type" => {}
            _ => rest.push((k.clone(), v.clone())),
        }
    }
    if !rest.is_empty() {
        // ALLOC: mapping parse, merge or error path; bounded by the mapping text (MAX_MAPPING_BYTES).
        return Err(MappingError::mapper_parsing(&format!(
            "unknown parameter [{}] on mapper [_routing] of type [null]",
            rest.first().map(|(k, _)| k.as_str()).unwrap_or_default()
        )));
    }
    Ok(required)
}
