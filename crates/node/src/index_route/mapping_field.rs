//! `GET /{index}/_mapping/field/{fields}`: the stored mapping of named fields
//! of one concrete index.

use std::sync::Arc;

use oss_coordinator::indices::admin::check_name;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use serde_json::{Map, Value};

use super::IndexService;
use super::mapping::not_found;
use crate::route_util::refuse;

/// The query parameters a field mapping read accepts and has nothing to do for.
const GET_PARAMS: &[&str] = &[
    "local",
    "include_defaults",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "master_timeout",
    "cluster_manager_timeout",
    "include_type_name",
];

/// The parameters of a `geo_point` the Java prints with `include_defaults`,
/// and what each is when the mapping leaves it out (keys come out sorted).
fn geo_point_defaults(stored: &Map<String, Value>) -> Map<String, Value> {
    // ALLOC: one field's rendering.
    let mut out = Map::new();
    out.insert("type".into(), "geo_point".into());
    for (key, default) in [
        ("boost", Value::from(1.0)),
        ("index", Value::Bool(true)),
        ("doc_values", Value::Bool(true)),
        ("store", Value::Bool(false)),
        ("meta", Value::Object(Map::new())),
        ("ignore_malformed", Value::Bool(false)),
        ("ignore_z_value", Value::Bool(true)),
        ("null_value", Value::Null),
    ] {
        out.insert(key.into(), stored.get(key).cloned().unwrap_or(default));
    }
    for (key, value) in stored {
        if !out.contains_key(key) {
            out.insert(key.clone(), value.clone());
        }
    }
    out
}

/// The definition of the field `name` in `mapping`, through `properties`
/// and the `fields` of a multi-field.
fn find<'m>(mapping: &'m Value, name: &str) -> Option<&'m Map<String, Value>> {
    let mut at = mapping.get("properties")?;
    let mut parts = name.split('.').peekable();
    while let Some(part) = parts.next() {
        let field = at.get(part)?;
        if parts.peek().is_none() {
            return field.as_object();
        }
        at = field.get("properties").or_else(|| field.get("fields"))?;
    }
    None
}

impl IndexService {
    /// Renders the named fields of one concrete index as stock does.
    pub fn field_mapping(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let index = req
            .path_param("index")
            .ok_or_else(|| RestError::illegal_argument("an index is required"))?;
        check_name(&index, false).map_err(super::refusal)?;
        let fields = req
            .path_param("fields")
            .ok_or_else(|| RestError::illegal_argument("a field is required"))?;
        let defaults = req.param("include_defaults").is_some_and(|v| v == "true");
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one buffer a request, buffer_bytes, reserved above.
        let mut buf = vec![0u8; self.buffer_bytes];
        let (_, target) = self.held(&index, &mut buf)?;
        let oss_meta::Target::Index(record) = target else {
            return Err(not_found(&index));
        };
        let mapping: Value = serde_json::from_str(record.mapping.as_deref().unwrap_or("{}"))
            .map_err(|e| refuse(500, "mapping_failure", e.to_string()))?;
        // ALLOC: one entry a named field, bounded by the request's path.
        let mut found = Map::new();
        for name in fields.split(',') {
            if name.contains('*') {
                return Err(refuse(
                    400,
                    "illegal_argument_exception",
                    "a wildcard field name is not supported by this node yet",
                ));
            }
            let Some(def) = find(&mapping, name) else {
                continue;
            };
            let rendered = if defaults {
                match def.get("type").and_then(Value::as_str) {
                    Some("geo_point") => geo_point_defaults(def),
                    _ => {
                        return Err(refuse(
                            400,
                            "illegal_argument_exception",
                            "include_defaults is served for geo_point fields only by this node yet",
                        ));
                    }
                }
            } else {
                def.clone()
            };
            let leaf = name.rsplit('.').next().unwrap_or(name);
            let mut one = Map::new();
            one.insert(leaf.into(), Value::Object(rendered));
            let mut entry = Map::new();
            entry.insert("full_name".into(), name.into());
            entry.insert("mapping".into(), Value::Object(one));
            found.insert(name.into(), Value::Object(entry));
        }
        let mut inner = Map::new();
        inner.insert("mappings".into(), Value::Object(found));
        let mut outer = Map::new();
        outer.insert(record.name.to_string(), Value::Object(inner));
        // ALLOC: the answer, bounded by the stored mapping.
        let body = serde_json::to_vec(&Value::Object(outer))
            .map_err(|e| refuse(500, "mapping_failure", e.to_string()))?;
        resp.send(200, JSON, &body)
    }
}

/// Registers the field mapping routes on `router`.
pub(super) fn routes(router: Router, service: &Arc<IndexService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in [
        "/{index}/_mapping/field/{fields}",
        "/{index}/_mappings/field/{fields}",
    ] {
        let read = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            GET_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| read.field_mapping(req, resp),
        )?;
    }
    Ok(router)
}

/// Visits matching stored field definitions without copying the selected mappings.
pub(super) fn project_fields(
    mapping: &str,
    expressions: &[&str],
    defaults: bool,
    mut visit: impl FnMut(&str, &str, &Map<String, Value>) -> Result<(), RestError>,
) -> Result<(), RestError> {
    if expressions.is_empty() {
        return Ok(());
    }
    // ALLOC: one parsed descriptor mapping, admitted by the metadata projection.
    let mapping: Value = serde_json::from_str(mapping)
        .map_err(|error| refuse(500, "mapping_failure", error.to_string()))?;
    if expressions
        .iter()
        .any(|pattern| oss_doc::mapping::simple_match(pattern, "_routing"))
        && let Some(routing) = mapping.get("_routing").and_then(Value::as_object)
        && routing.get("required").and_then(Value::as_bool) == Some(true)
    {
        visit("_routing", "_routing", routing)?;
    }
    let Some(properties) = mapping.get("properties").and_then(Value::as_object) else {
        return Ok(());
    };
    walk_fields(
        properties,
        &mut String::new(),
        &mut |name, leaf, definition| {
            if !expressions
                .iter()
                .any(|expression| oss_doc::mapping::simple_match(expression, name))
            {
                return Ok(());
            }
            if defaults {
                if definition.get("type").and_then(Value::as_str) != Some("geo_point") {
                    return Err(refuse(
                        400,
                        "illegal_argument_exception",
                        "include_defaults is served for geo_point fields only by this node yet",
                    ));
                }
                visit(name, leaf, &geo_point_defaults(definition))
            } else {
                visit(name, leaf, definition)
            }
        },
    )
}

fn walk_fields(
    definitions: &Map<String, Value>,
    path: &mut String,
    visit: &mut impl FnMut(&str, &str, &Map<String, Value>) -> Result<(), RestError>,
) -> Result<(), RestError> {
    for (name, definition) in definitions {
        let Some(definition) = definition.as_object() else {
            continue;
        };
        let prefix = path.len();
        if prefix != 0 {
            path.push('.');
        }
        // ALLOC: one reusable qualified field name, at most the raw mapping length.
        path.push_str(name);
        if definition
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| !matches!(kind, "object" | "nested"))
        {
            visit(path, name.rsplit('.').next().unwrap_or(name), definition)?;
        }
        for key in ["properties", "fields"] {
            if let Some(children) = definition.get(key).and_then(Value::as_object) {
                walk_fields(children, path, visit)?;
            }
        }
        path.truncate(prefix);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_field_is_found_through_properties_and_multi_fields() {
        let mapping: Value = serde_json::from_str(
            r#"{"properties":{"a":{"properties":{"b":{"type":"keyword","fields":{"c":{"type":"text"}}}}}}}"#,
        )
        .expect("json");
        assert_eq!(
            find(&mapping, "a.b").and_then(|f| f.get("type")),
            Some(&"keyword".into())
        );
        assert_eq!(
            find(&mapping, "a.b.c").and_then(|f| f.get("type")),
            Some(&"text".into())
        );
        assert!(find(&mapping, "a.x").is_none());
        assert!(find(&mapping, "z").is_none());
        assert!(find(&Value::Null, "a").is_none());
    }

    #[test]
    fn the_defaults_fill_what_the_mapping_leaves_out() {
        let stored: Map<String, Value> = serde_json::from_str(
            r#"{"type":"geo_point","ignore_malformed":true,"null_value":{"lat":1,"lon":2}}"#,
        )
        .expect("json");
        let out = geo_point_defaults(&stored);
        let mut keys: Vec<&str> = out.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "boost",
                "doc_values",
                "ignore_malformed",
                "ignore_z_value",
                "index",
                "meta",
                "null_value",
                "store",
                "type"
            ]
        );
        assert_eq!(out["ignore_malformed"], Value::Bool(true));
        assert_eq!(out["ignore_z_value"], Value::Bool(true));
    }
}
