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
/// A `script` is read as its Painless source; the node checks it compiles.
pub(super) fn grouping(
    node: &Json,
    root: &[(String, Json)],
) -> Result<(String, Option<String>), MappingError> {
    let Json::Obj(members) = node else {
        return Err(MappingError::mapper_parsing(
            "[context_aware_grouping] must be an object",
        ));
    };
    let mut fields: Option<&Json> = None;
    let mut script: Option<String> = None;
    for (k, v) in members {
        match k.as_str() {
            "fields" => fields = Some(v),
            "script" => script = Some(script_source(v)?),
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
    Ok(((*name).to_owned(), script))
}

/// The Painless source of a grouping `script`: an inline script object with
/// `source` (and `lang` painless, or none); a bare string is the source.
fn script_source(node: &Json) -> Result<String, MappingError> {
    // ALLOC: one script source, for the mapping's lifetime.
    let Json::Obj(members) = node else {
        return match node {
            Json::Str(s) => Ok(s.clone()),
            _ => Err(MappingError::mapper_parsing(
                "[script] on [context_aware_grouping] must be an object",
            )),
        };
    };
    let mut source = None;
    for (k, v) in members {
        match (k.as_str(), v) {
            ("source" | "inline", Json::Str(s)) => source = Some(s.clone()),
            ("lang", Json::Str(l)) if l == "painless" => {}
            ("lang", _) => {
                return Err(MappingError::illegal_argument(
                    "context_aware_grouping only supports painless script",
                ));
            }
            ("params", Json::Obj(p)) if p.is_empty() => {}
            // ALLOC: error path only.
            (other, _) => {
                return Err(MappingError::mapper_parsing(&format!(
                    "unknown parameter [{other}] on [script] of [context_aware_grouping]"
                )));
            }
        }
    }
    source.ok_or_else(|| {
        MappingError::mapper_parsing("[source] in the script of context_aware_grouping is required")
    })
}

/// The grouping a merge of `update` into `current` keeps: an update may
/// set it once and may not change it.
pub(super) fn merge_grouping(
    current: &Option<Grouping>,
    update: &Option<Grouping>,
) -> Result<Option<Grouping>, MappingError> {
    match (current, update) {
        (current, None) => Ok(current.clone()),
        (None, next) => Ok(next.clone()),
        (Some(a), Some(b)) if a == b => Ok(Some(a.clone())),
        (Some(a), Some(b)) if a.field == b.field => Err(MappingError::illegal_argument(
            "Mapper for [context_aware_grouping] conflicts with existing mapper:\n\tCannot update parameter [script]",
        )),
        (Some(a), Some(b)) => {
            let (a, b) = (&a.field, &b.field);
            // ALLOC: error path only.
            Err(MappingError::illegal_argument(&format!(
                "Mapper for [context_aware_grouping] conflicts with existing mapper:\n\tCannot update parameter [fields] from [[{a}]] to [[{b}]]"
            )))
        }
    }
}

/// Writes `"context_aware_grouping":{"fields":[...]}` as a root member.
pub(super) fn write_grouping(grouping: Option<&Grouping>, out: &mut String, first: &mut bool) {
    let Some(g) = grouping else {
        return;
    };
    if !*first {
        out.push(',');
    }
    *first = false;
    out.push_str("\"context_aware_grouping\":{\"fields\":[");
    out.push_str(&Json::Str(g.field.clone()).to_json());
    out.push(']');
    if let Some(script) = &g.script {
        out.push_str(",\"script\":{\"source\":");
        out.push_str(&Json::Str(script.clone()).to_json());
        out.push_str(",\"lang\":\"painless\"}");
    }
    out.push('}');
}

/// Removes the root's `context_aware_grouping` from `members` and reads it.
pub(super) fn take_grouping(
    members: &mut Vec<(String, Json)>,
) -> Result<Option<Grouping>, MappingError> {
    let Some(at) = members
        .iter()
        .position(|(k, _)| k == "context_aware_grouping")
    else {
        return Ok(None);
    };
    let (_, node) = members.remove(at);
    grouping(&node, members).map(|(field, script)| Some(Grouping { field, script }))
}

impl Mapping {
    /// The field `context_aware_grouping` groups segments by, when set.
    pub fn context_aware_grouping(&self) -> Option<&str> {
        self.grouping.as_ref().map(|g| g.field.as_str())
    }

    /// The Painless source `context_aware_grouping` names the bucket with,
    /// when it has a script.
    pub fn context_aware_grouping_script(&self) -> Option<&str> {
        self.grouping.as_ref()?.script.as_deref()
    }
}

/// A root `context_aware_grouping`: its field and optional script source.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Grouping {
    field: String,
    script: Option<String>,
}
