//! `GET /{index}/_mapping/field/{fields}`: the stored mapping of named fields
//! of one concrete index.

use std::sync::Arc;

use oss_coordinator::indices::admin::check_name;
use oss_doc::mapping::{FieldType, Leaf, Value as Param};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use serde_json::{Map, Value};

use super::IndexService;
use super::mapping::not_found;
use crate::route_util::{refuse, simple_match};

/// The query parameters a field mapping read accepts.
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

/// Room per rendered definition for the mapper table, JSON map nodes,
/// parameter names and serialized defaults. Stored values are charged
/// against the descriptor separately.
const DEFAULT_BYTES: usize = 8192;

/// Project the mapper's parameter table onto a response copy. Parameters
/// that inherit values follow table order, just as in TextParams.Analyzers.
fn fill_defaults(
    out: &mut Map<String, Value>,
    reserve: &mut impl FnMut(usize) -> Result<(), RestError>,
) -> Result<(), RestError> {
    let name = out.get("type").and_then(Value::as_str).unwrap_or_default();
    let ty = match name {
        "constant_keyword" => return Ok(()),
        "match_only_text" => FieldType::Text,
        _ => FieldType::from_name(name)
            .filter(|ty| *ty != FieldType::Knn)
            .ok_or_else(|| {
                RestError::illegal_argument(format!(
                    "include_defaults is not supported for field type [{name}]"
                ))
            })?,
    };
    reserve(DEFAULT_BYTES)?;
    // ALLOC: one fixed mapper table, reserved above.
    let leaf = Leaf::new(ty);
    for def in ty.defs() {
        let key = def.name;
        // The keyword mapper omits AUTO even with include_defaults.
        if out.contains_key(key) || key == "multi_value" {
            continue;
        }
        let value = match key {
            "search_analyzer" => out.get("analyzer").cloned().unwrap_or_default(),
            "search_quote_analyzer" => out.get("search_analyzer").cloned().unwrap_or_default(),
            "fielddata_frequency_filter" => serde_json::json!({
                "min":0.0, "max":2147483647.0, "min_segment_size":0
            }),
            "orientation" => "RIGHT".into(),
            _ => match leaf.get(key) {
                Some(Param::Bool(v) | Param::Explicit(v, _)) => (*v).into(),
                Some(Param::Int(v)) => (*v).into(),
                Some(Param::Float(v)) => (*v).into(),
                Some(Param::Str(v)) => v.clone().into(),
                Some(Param::Meta(_) | Param::Relations(_)) => Value::Object(Map::new()),
                Some(Param::Null) => Value::Null,
                _ => {
                    return Err(refuse(
                        500,
                        "mapping_failure",
                        format!("unknown default for [{key}]"),
                    ));
                }
            },
        };
        out.insert(key.into(), value);
    }
    if matches!(ty, FieldType::GeoPoint | FieldType::GeoShape) {
        out.entry("boost").or_insert(Value::from(1.0));
    }
    if let Some(fields) = out.get_mut("fields").and_then(Value::as_object_mut) {
        for child in fields.values_mut().filter_map(Value::as_object_mut) {
            fill_defaults(child, reserve)?;
        }
    }
    Ok(())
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

fn container(def: &Map<String, Value>) -> bool {
    def.contains_key("properties")
        || matches!(
            def.get("type").and_then(Value::as_str),
            Some("object" | "nested")
        )
}

/// Visit each mapped leaf once, using one path buffer across siblings.
/// The JSON decoder bounds the mapping depth.
fn visit(
    fields: Option<&Value>,
    path: &mut String,
    emit: &mut impl FnMut(&str, &Map<String, Value>) -> Result<(), RestError>,
) -> Result<(), RestError> {
    let Some(fields) = fields.and_then(Value::as_object) else {
        return Ok(());
    };
    let prefix = path.len();
    for (name, value) in fields {
        let Some(def) = value.as_object() else {
            continue;
        };
        if prefix != 0 {
            path.push('.');
        }
        path.push_str(name);
        if container(def) {
            visit(def.get("properties"), path, emit)?;
        } else {
            emit(path, def)?;
            visit(def.get("fields"), path, emit)?;
        }
        path.truncate(prefix);
    }
    Ok(())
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
        let (_, defaults) = super::get::read_options(req)?;
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one buffer a request, buffer_bytes, reserved above.
        let mut buf = vec![0u8; self.buffer_bytes];
        let (_, target) = self.held(&index, &mut buf)?;
        let oss_meta::Target::Index(record) = target else {
            return Err(not_found(&index));
        };
        let inner = Self::field_entry(
            req,
            record.mapping.as_deref().unwrap_or("{}"),
            &fields,
            defaults,
        )?;
        let mut outer = Map::new();
        outer.insert(record.name.to_string(), inner);
        // ALLOC: the answer, bounded by the stored mapping.
        let body = serde_json::to_vec(&Value::Object(outer))
            .map_err(|e| refuse(500, "mapping_failure", e.to_string()))?;
        resp.send(200, JSON, &body)
    }

    pub(super) fn field_entry(
        req: &mut Request<'_>,
        stored: &str,
        fields: &str,
        defaults: bool,
    ) -> Result<Value, RestError> {
        // ALLOC: JSON decoding, path scratch and copies of leaf definitions.
        req.body().reserve(stored.len().saturating_mul(64))?;
        let mapping: Value = serde_json::from_str(stored)
            .map_err(|e| refuse(500, "mapping_failure", e.to_string()))?;
        // ALLOC: one entry per matching leaf. A long shared object prefix can
        // appear many times in the reply, so charge each expanded path.
        let mut found = Map::new();
        let mut add = |name: &str, def: &Map<String, Value>| -> Result<(), RestError> {
            if found.contains_key(name) {
                return Ok(());
            }
            req.body()
                .reserve(2048usize.saturating_add(name.len().saturating_mul(40)))?;
            let mut rendered = def.clone();
            if defaults {
                fill_defaults(&mut rendered, &mut |bytes| req.body().reserve(bytes))?;
            }
            let leaf = name.rsplit('.').next().unwrap_or(name);
            let mut one = Map::new();
            one.insert(leaf.into(), Value::Object(rendered));
            let mut entry = Map::new();
            entry.insert("full_name".into(), name.into());
            entry.insert("mapping".into(), Value::Object(one));
            found.insert(name.into(), Value::Object(entry));
            Ok(())
        };
        if fields.contains('*') {
            visit(
                mapping.get("properties"),
                &mut String::new(),
                &mut |name, def| {
                    if fields.split(',').any(|pattern| simple_match(pattern, name)) {
                        add(name, def)?;
                    }
                    Ok(())
                },
            )?;
        } else {
            for name in fields.split(',') {
                if let Some(def) = find(&mapping, name)
                    && !container(def)
                {
                    add(name, def)?;
                }
            }
        }
        // Core metadata mappers emit an empty mapping unless configured.
        for name in [
            "_id",
            "_index",
            "_version",
            "_seq_no",
            "_routing",
            "_ignored",
            "_field_names",
            "_doc_count",
            "_source",
            "_nested_path",
            "_data_stream_timestamp",
        ] {
            if found.contains_key(name)
                || !fields.split(',').any(|pattern| simple_match(pattern, name))
            {
                continue;
            }
            req.body().reserve(2048)?;
            // ALLOC: fixed metadata entries reserved above, configuration charged with the descriptor.
            let mut one = Map::new();
            if let Some(config) = mapping.get(name).filter(|v| v.is_object()) {
                one.insert(name.into(), config.clone());
            }
            let mut entry = Map::new();
            entry.insert("full_name".into(), name.into());
            entry.insert("mapping".into(), Value::Object(one));
            found.insert(name.into(), Value::Object(entry));
        }
        let mut inner = Map::new();
        inner.insert("mappings".into(), Value::Object(found));
        Ok(Value::Object(inner))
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
    fn field_defaults_handle_specialized_types() {
        for (ty, key, expected) in [
            ("geo_shape", "orientation", Value::from("RIGHT")),
            ("geo_point", "null_value", Value::Null),
            ("rank_feature", "positive_score_impact", true.into()),
            ("match_only_text", "analyzer", "default".into()),
            ("wildcard", "ignore_above", i32::MAX.into()),
            ("join", "eager_global_ordinals", true.into()),
            ("percolator", "meta", Value::Object(Map::new())),
        ] {
            let mut def = Map::from_iter([("type".into(), ty.into())]);
            fill_defaults(&mut def, &mut |_| Ok(())).expect("supported type");
            assert_eq!(def.get(key), Some(&expected), "{ty}");
            assert_eq!(def["type"], ty);
        }
        for stored in [
            r#"{"type":"constant_keyword","value":"foo"}"#,
            r#"{"type":"alias","path":"foo"}"#,
        ] {
            let mut def: Map<String, Value> = serde_json::from_str(stored).unwrap();
            let before = def.clone();
            fill_defaults(&mut def, &mut |_| Ok(())).unwrap();
            assert_eq!(def, before);
        }
        for ty in ["knn_vector", "unknown"] {
            let mut def = Map::from_iter([("type".into(), ty.into())]);
            assert!(fill_defaults(&mut def, &mut |_| Ok(())).is_err());
        }
    }

    #[test]
    fn the_defaults_fill_what_the_mapping_leaves_out() {
        let stored: Map<String, Value> = serde_json::from_str(
            r#"{"type":"geo_point","ignore_malformed":true,"null_value":{"lat":1,"lon":2}}"#,
        )
        .expect("json");
        let mut out = stored;
        fill_defaults(&mut out, &mut |_| Ok(())).expect("geo defaults");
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
