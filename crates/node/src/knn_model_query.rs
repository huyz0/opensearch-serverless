//! What a model search is asked: its query, sort and `_source` choices,
//! and the shape of a hit.

use oss_rest::RestError;
use serde_json::{Value, json};

use crate::route_util::refuse;

/// The plugin's model index, shown as every hit's `_index`.
const INDEX: &str = ".opensearch-knn-models";

fn bad(reason: impl Into<String>) -> RestError {
    refuse(400, "illegal_argument_exception", reason)
}

/// One hit: the model without its blob, as the plugin's search shows a
/// stored model (`model_definition` as text, `data_type` upper case).
pub(crate) fn hit(id: &str, mut model: Value, sorted: bool, excludes: &Excludes) -> Value {
    if let Some(fields) = model.as_object_mut() {
        fields.remove("model_blob");
        if let Some(def) = fields.get("model_definition").filter(|d| d.is_object()) {
            let text = def.to_string();
            fields.insert("model_definition".into(), Value::from(text));
        }
        if let Some(Value::String(t)) = fields.get_mut("data_type") {
            *t = t.to_uppercase();
        }
    }
    if let Some(fields) = model.as_object_mut() {
        for name in &excludes.names {
            fields.remove(name);
        }
    }
    let mut out = json!({"_index": INDEX, "_id": id, "_score": if sorted { Value::Null } else { json!(1.0) }, "_source": model});
    if excludes.no_source {
        out.as_object_mut().map(|o| o.remove("_source"));
    }
    if sorted {
        out["sort"] = json!([id]);
    }
    out
}

/// The fields a search leaves out of each hit besides `model_blob`.
pub(crate) struct Excludes {
    pub(crate) names: Vec<String>,
    pub(crate) no_source: bool,
}

/// Reads `_source_excludes` and the body's `_source` (`false`, a field, a
/// list of them, or `{"excludes": ...}`).
pub(crate) fn source_excludes(param: Option<&str>, body: Option<&Value>) -> Excludes {
    // ALLOC: the names a request excludes, bounded by the request.
    let mut names: Vec<String> = param
        .map(|p| p.split(',').map(str::to_owned).collect())
        .unwrap_or_default();
    let mut no_source = false;
    let listed = |v: &Value, into: &mut Vec<String>| match v {
        Value::String(s) => into.push(s.clone()),
        Value::Array(a) => into.extend(a.iter().filter_map(|x| x.as_str().map(str::to_owned))),
        _ => {}
    };
    match body {
        Some(Value::Bool(false)) => no_source = true,
        Some(Value::Object(o)) => {
            if let Some(e) = o.get("excludes").or_else(|| o.get("exclude")) {
                listed(e, &mut names);
            }
        }
        _ => {}
    }
    Excludes { names, no_source }
}

/// What a model search selects.
pub(crate) enum Query {
    All,
    Ids(Vec<String>),
    State(String),
}

impl Query {
    pub(crate) fn of(query: Option<&Value>) -> Result<Self, RestError> {
        let Some(query) = query else {
            return Ok(Self::All);
        };
        let one = query
            .as_object()
            .filter(|m| m.len() == 1)
            .ok_or_else(|| bad("a query must be one object with one query type"))?;
        match one.iter().next() {
            Some((kind, _)) if kind == "match_all" => Ok(Self::All),
            Some((kind, body)) if kind == "ids" => Ok(Self::Ids(
                body.get("values")
                    .and_then(Value::as_array)
                    .map(|v| {
                        v.iter()
                            .filter_map(|x| x.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default(),
            )),
            Some((kind, body)) if kind == "term" => {
                let state = body.get("state").and_then(|s| {
                    s.as_str()
                        .or_else(|| s.get("value").and_then(Value::as_str))
                });
                state
                    .map(|s| Self::State(s.to_owned()))
                    .ok_or_else(|| bad("only a term on [state] is served"))
            }
            Some((kind, _)) => Err(bad(format!(
                "query [{kind}] is not served: it would read every model, so only match_all, ids and a term on state are"
            ))),
            None => Err(bad("empty query")),
        }
    }
}

/// The order a search sorts in: ascending or descending model id.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Order {
    Asc,
    Desc,
}

/// The one sort a search may name: `model_id`, either way.
pub(crate) fn sort_of(sort: Option<&Value>) -> Result<Option<Order>, RestError> {
    let Some(sort) = sort.filter(|s| !s.is_null()) else {
        return Ok(None);
    };
    let first = match sort {
        Value::Array(items) if items.len() == 1 => &items[0],
        Value::Array(_) => return Err(bad("a search sorts by [model_id] alone")),
        one => one,
    };
    let order = match first {
        Value::String(field) if field == "model_id" => "asc",
        Value::Object(m) if m.len() == 1 => match m.get("model_id") {
            Some(Value::String(o)) => o,
            Some(Value::Object(o)) => o.get("order").and_then(Value::as_str).unwrap_or("asc"),
            _ => return Err(bad("a search sorts by [model_id] alone")),
        },
        _ => return Err(bad("a search sorts by [model_id] alone")),
    };
    match order {
        "asc" => Ok(Some(Order::Asc)),
        "desc" => Ok(Some(Order::Desc)),
        other => Err(bad(format!("sort order [{other}] is not asc or desc"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_hit_projects_text_definition_and_does_not_expose_its_blob() {
        let stored = json!({
            "model_blob": "opaque",
            "model_definition": {"dimension": 3},
            "data_type": "float",
            "description": "kept internally"
        });
        let selection = json!({"excludes": "description"});
        let result = hit(
            "one",
            stored.clone(),
            true,
            &source_excludes(None, Some(&selection)),
        );
        assert_eq!(result["sort"], json!(["one"]));
        assert_eq!(
            result["_source"],
            json!({"model_definition": "{\"dimension\":3}", "data_type": "FLOAT"})
        );
        let invalid_excludes = json!({"excludes": false});
        let result = hit(
            "one",
            stored,
            false,
            &source_excludes(Some("description"), Some(&invalid_excludes)),
        );
        assert_eq!(result["_score"], 1.0);
        assert!(result.get("sort").is_none());
        assert!(result["_source"].get("description").is_none());
        assert!(result["_source"].get("model_blob").is_none());
    }

    #[test]
    fn model_search_sorts_only_by_model_id_and_rejects_an_empty_query() {
        assert!(matches!(
            sort_of(Some(&json!("model_id"))),
            Ok(Some(Order::Asc))
        ));
        for input in [
            json!(["model_id", "_score"]),
            json!("_score"),
            json!({"model_id": "none"}),
        ] {
            assert_eq!(
                sort_of(Some(&input)).err().expect("invalid sort").status(),
                400
            );
        }
        assert_eq!(
            Query::of(Some(&json!({})))
                .err()
                .expect("empty query")
                .status(),
            400
        );
    }
}
