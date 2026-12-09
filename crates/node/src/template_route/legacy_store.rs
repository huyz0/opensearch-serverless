//! `PUT|POST|DELETE|GET|HEAD /_template[/{name}]`: a legacy template is
//! kept in the composable index-template set under `~legacy~{name}`,
//! translated at put and back at get, so create-time inheritance, the
//! cached snapshot and the stored format are the composable ones.
//!
//! Ported from `RestPutIndexTemplateAction`, `RestGetIndexTemplateAction`
//! and `RestDeleteIndexTemplateAction`
//! (server/src/main/java/org/opensearch/rest/action/admin/indices/) at
//! OpenSearch 3.10.0.

use oss_coordinator::template_admin::{ACKNOWLEDGED, Kind, concrete_name, select, validate};
use oss_format::MAX_DOC_BYTES;
use oss_rest::{JSON, Method, Request, Response, RestError};
use serde_json::{Map, Value};

use super::{TemplateService, failed, missing};
use crate::route_util::{read_body, refuse, refused};

/// The reserved prefix a legacy template's stored name carries.
pub(super) const PREFIX: &str = "~legacy~";

/// The top-level keys a legacy put takes.
const KEYS: [&str; 7] = [
    "index_patterns",
    "template",
    "order",
    "version",
    "settings",
    "mappings",
    "aliases",
];

fn bad(reason: impl Into<String>) -> RestError {
    refuse(400, "illegal_argument_exception", reason)
}

/// The composable document a legacy body stands for.
fn to_composable(body: &[u8]) -> Result<Vec<u8>, RestError> {
    let Ok(Value::Object(legacy)) = serde_json::from_slice::<Value>(body) else {
        return Err(refuse(
            400,
            "malformed_body",
            "could not parse the template: the body is not a JSON object",
        ));
    };
    if let Some(key) = legacy.keys().find(|k| !KEYS.contains(&k.as_str())) {
        // ALLOC: error path; one message.
        return Err(bad(format!("unknown key [{key}] in the template")));
    }
    let patterns = match legacy
        .get("index_patterns")
        .or_else(|| legacy.get("template"))
    {
        Some(Value::String(one)) => vec![Value::String(one.clone())],
        Some(Value::Array(many)) if many.iter().all(Value::is_string) && !many.is_empty() => {
            many.clone()
        }
        _ => return Err(bad("Index patterns must not be null or empty; got null")),
    };
    let int = |key: &str| -> Result<Option<Value>, RestError> {
        match legacy.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(v) if v.is_i64() => Ok(Some(v.clone())),
            // ALLOC: error path; one message.
            Some(_) => Err(bad(format!("[{key}] must be an integer"))),
        }
    };
    let mut composable = Map::new();
    composable.insert("index_patterns".into(), Value::Array(patterns));
    composable.insert("priority".into(), int("order")?.unwrap_or(Value::from(0)));
    if let Some(version) = int("version")? {
        composable.insert("version".into(), version);
    }
    let mut template = Map::new();
    for key in ["settings", "mappings", "aliases"] {
        match legacy.get(key) {
            None | Some(Value::Null) => {}
            Some(v @ Value::Object(_)) => {
                template.insert(key.into(), v.clone());
            }
            // ALLOC: error path; one message.
            Some(_) => return Err(bad(format!("[{key}] must be an object"))),
        }
    }
    composable.insert("template".into(), Value::Object(template));
    serde_json::to_vec(&Value::Object(composable))
        .map_err(|e| refuse(500, "template_failure", e.to_string()))
}

/// The legacy answer for one stored composable document.
fn to_legacy(stored: &[u8]) -> String {
    let doc: Value = serde_json::from_slice(stored).unwrap_or(Value::Null);
    let template = doc.get("template");
    let part = |key: &str| template.and_then(|t| t.get(key));
    let json =
        |v: Option<&Value>, empty: &str| v.map_or_else(|| empty.to_owned(), Value::to_string);
    // ALLOC: the answer, the size of the definition.
    let mut out = format!(
        "{{\"order\":{},\"index_patterns\":{},\"settings\":{},\"mappings\":{},\"aliases\":{}",
        json(doc.get("priority"), "0"),
        json(doc.get("index_patterns"), "[]"),
        json(part("settings"), "{}"),
        json(part("mappings"), "{}"),
        json(part("aliases"), "{}"),
    );
    if let Some(version) = doc.get("version") {
        out.push_str(&format!(",\"version\":{version}"));
    }
    out.push('}');
    out
}

impl TemplateService {
    /// The legacy templates by their own names, with their stored bodies.
    pub(super) fn legacy_templates(
        &self,
        req: &mut Request<'_>,
    ) -> Result<Vec<(String, Vec<u8>)>, RestError> {
        Ok(self
            .all_index_templates(req)?
            .into_iter()
            .filter_map(|(n, b)| n.strip_prefix(PREFIX).map(|n| (n.to_owned(), b)))
            // ALLOC: the legacy templates, at most the set's cap.
            .collect())
    }

    /// Handles one legacy request.
    pub(super) fn handle_legacy(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let name = req.path_param("name").map(|n| n.into_owned());
        let method = req.method();
        match method {
            Method::Put | Method::Post | Method::Delete => {
                let name = name.ok_or_else(|| RestError::illegal_argument("a name is required"))?;
                concrete_name(&name).map_err(refused)?;
                let stored = format!("{PREFIX}{name}");
                if method == Method::Delete {
                    req.body().reserve(self.buffer_bytes)?;
                    // ALLOC: one marker buffer a request, buffer_bytes, reserved above.
                    let mut marker = vec![0u8; self.buffer_bytes];
                    let there = self
                        .index
                        .docs
                        .delete(&stored, &mut marker)
                        .map_err(|e| failed(Kind::Index, &name, &e))?;
                    return if there {
                        resp.send(200, JSON, ACKNOWLEDGED.as_bytes())
                    } else {
                        Err(missing(&name))
                    };
                }
                let body = read_body(req, MAX_DOC_BYTES, "a template is larger than 1 MiB")?;
                if body.is_empty() {
                    return Err(refuse(400, "missing_body", "a template body is required"));
                }
                let composable = to_composable(&body)?;
                validate(Kind::Index, &composable).map_err(refused)?;
                super::settings_check::check(&composable)?;
                let create = req.param("create").is_some_and(|v| &*v == "true");
                req.body().reserve(self.buffer_bytes)?;
                // ALLOC: one marker buffer a request, buffer_bytes, reserved above.
                let mut marker = vec![0u8; self.buffer_bytes];
                self.index
                    .docs
                    .put(&stored, &composable, create, &mut marker)
                    .map_err(|e| failed(Kind::Index, &name, &e))?;
                resp.send(200, JSON, ACKNOWLEDGED.as_bytes())
            }
            _ => {
                let found = self.legacy_templates(req)?;
                let selected = select(
                    found.iter().map(|(n, b)| (n.as_str(), b.as_slice())),
                    name.as_deref(),
                );
                if method == Method::Head {
                    let there = selected.is_ok_and(|f| !f.is_empty());
                    return resp.send(if there { 200 } else { 404 }, JSON, b"");
                }
                // A name nothing holds is 404; a wildcard that matches
                // nothing is `{}`.
                let selected = selected.map_err(refused)?;
                let mut out = String::from("{");
                for (i, (n, body)) in selected.iter().enumerate() {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(&Value::String((*n).to_owned()).to_string());
                    out.push(':');
                    out.push_str(&to_legacy(body));
                }
                out.push('}');
                resp.send(200, JSON, out.as_bytes())
            }
        }
    }
}
