//! The root options of a mapping that are not fields: `_routing`,
//! `date_detection`, `numeric_detection` and `dynamic_templates`.

use super::Mapping;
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

/// `context_aware_grouping`: `{"fields": [<one mapped field>]}`, the field
/// segments are grouped by (`ContextAwareGroupingFieldMapper`). `root` is
/// the root mapping's members, whose `properties` the field must come from.
/// A `script` is not served yet.
pub(super) fn grouping(node: &Json, root: &[(String, Json)]) -> Result<String, MappingError> {
    let Json::Obj(members) = node else {
        return Err(MappingError::mapper_parsing(
            "[context_aware_grouping] must be an object",
        ));
    };
    let mut fields: Option<&Json> = None;
    for (k, v) in members {
        match k.as_str() {
            "fields" => fields = Some(v),
            "script" => {
                return Err(MappingError::unsupported(
                    "[script] on [context_aware_grouping]",
                ));
            }
            other => {
                // ALLOC: error path only.
                return Err(MappingError::mapper_parsing(&format!(
                    "unknown parameter [{other}] on mapper [context_aware_grouping] of type [context_aware_grouping]"
                )));
            }
        }
    }
    let Some(fields) = fields else {
        return Err(MappingError::mapper_parsing(
            "[fields] in context_aware_grouping is required",
        ));
    };
    let Json::Arr(names) = fields else {
        // ALLOC: error path only.
        return Err(MappingError::mapper_parsing(&format!(
            "Expected [fields] to be a list of strings but got [{}]",
            fields.to_json()
        )));
    };
    let names: Vec<&str> = names
        .iter()
        .map(|n| match n {
            Json::Str(s) => Ok(s.as_str()),
            // ALLOC: error path only.
            other => Err(MappingError::mapper_parsing(&format!(
                "Expected [fields] to be a list of strings but got [{}]",
                other.to_json()
            ))),
        })
        .collect::<Result<_, _>>()?;
    let [name] = names.as_slice() else {
        return Err(MappingError::mapper_parsing(if names.is_empty() {
            "Expected [fields] in context_aware_grouping to have one value"
        } else {
            "Currently [fields] in context_aware_grouping does not support multiple values"
        }));
    };
    let properties = match root.iter().find(|(k, _)| k == "properties") {
        Some((_, Json::Obj(p))) => p.as_slice(),
        _ => &[],
    };
    if !properties.iter().any(|(k, _)| k == name) {
        // ALLOC: error path only.
        let have: Vec<&str> = properties.iter().map(|(k, _)| k.as_str()).collect();
        return Err(MappingError::mapper_parsing(&format!(
            "[fields] should be from properties: [{}] but found [[{name}]]",
            have.join(", ")
        )));
    }
    // ALLOC: one name, for the mapping's lifetime.
    Ok((*name).to_owned())
}

/// The grouping a merge of `update` into `current` keeps: an update may
/// set it once and may not change it.
pub(super) fn merge_grouping(
    current: &Option<String>,
    update: &Option<String>,
) -> Result<Option<String>, MappingError> {
    match (current, update) {
        (current, None) => Ok(current.clone()),
        (None, next) => Ok(next.clone()),
        (Some(a), Some(b)) if a == b => Ok(Some(a.clone())),
        (Some(a), Some(b)) => {
            // ALLOC: error path only.
            Err(MappingError::illegal_argument(&format!(
                "Mapper for [context_aware_grouping] conflicts with existing mapper:\n\tCannot update parameter [fields] from [[{a}]] to [[{b}]]"
            )))
        }
    }
}

/// Writes `"context_aware_grouping":{"fields":[...]}` as a root member.
pub(super) fn write_grouping(grouping: Option<&str>, out: &mut String, first: &mut bool) {
    let Some(g) = grouping else {
        return;
    };
    if !*first {
        out.push(',');
    }
    *first = false;
    out.push_str("\"context_aware_grouping\":{\"fields\":[");
    out.push_str(&Json::Str(g.to_owned()).to_json());
    out.push_str("]}");
}

/// Removes the root's `context_aware_grouping` from `members` and reads it.
pub(super) fn take_grouping(
    members: &mut Vec<(String, Json)>,
) -> Result<Option<String>, MappingError> {
    let Some(at) = members
        .iter()
        .position(|(k, _)| k == "context_aware_grouping")
    else {
        return Ok(None);
    };
    let (_, node) = members.remove(at);
    grouping(&node, members).map(Some)
}

impl Mapping {
    /// The field `context_aware_grouping` groups segments by, when set.
    pub fn context_aware_grouping(&self) -> Option<&str> {
        self.grouping.as_deref()
    }
}
