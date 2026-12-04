//! `GET /_plugins/_query/settings`: the SQL plugin's settings as stock names
//! them, read from this node's switches and limits
//! (docs/specs/sql-query-settings/SPEC.md).

use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value};

use super::SqlService;
use crate::route_util::refuse;

impl SqlService {
    /// The settings read: `plugins.sql.enabled`, `plugins.ppl.enabled` and
    /// `plugins.query.size_limit`, under `persistent`.
    pub(super) fn settings(
        &self,
        _: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let body = format!(
            "{{\"persistent\":{{\"plugins\":{{\"sql\":{{\"enabled\":{}}},\
             \"ppl\":{{\"enabled\":{}}},\"query\":{{\"size_limit\":{}}}}}}},\"transient\":{{}}}}",
            self.enabled(false),
            self.enabled(true),
            self.limits.size_limit
        );
        resp.send(200, JSON, body.as_bytes())
    }
}

/// The `PUT /_cluster/settings` body for a `PUT /_plugins/_query/settings` one: `plugins.sql.enabled`
/// and `plugins.ppl.enabled`, flat or nested, under `persistent` or `transient`, become
/// `serverless.sql.enabled` and `serverless.ppl.enabled` under `persistent` (the register
/// has no transient scope).
///
/// # Errors
///
/// 400 for a body that is not an object of settings; 501 for any other setting, among them
/// `plugins.query.size_limit`, which is a node setting here.
pub(crate) fn translate_write(body: &[u8]) -> Result<Vec<u8>, RestError> {
    let bad = || {
        refuse(
            400,
            "x_content_parse_exception",
            "request body is not a settings object",
        )
    };
    let v: Value = serde_json::from_slice(body).map_err(|_| bad())?;
    let root = v.as_object().ok_or_else(bad)?;
    let mut out = Map::new();
    for scope in ["persistent", "transient"] {
        if let Some(settings) = root.get(scope) {
            flatten("", settings, &mut out)?;
        }
    }
    Ok(Value::Object(Map::from_iter([(
        "persistent".to_owned(),
        Value::Object(out),
    )]))
    .to_string()
    .into_bytes())
}

fn flatten(prefix: &str, v: &Value, out: &mut Map<String, Value>) -> Result<(), RestError> {
    if let (Some(obj), false) = (v.as_object(), prefix.is_empty() && !v.is_object()) {
        for (k, inner) in obj {
            let key = if prefix.is_empty() {
                k.clone()
            } else {
                format!("{prefix}.{k}")
            };
            flatten(&key, inner, out)?;
        }
        return Ok(());
    }
    let target = match prefix {
        "plugins.sql.enabled" => "serverless.sql.enabled",
        "plugins.ppl.enabled" => "serverless.ppl.enabled",
        other => {
            return Err(refuse(
                501,
                "not_implemented",
                format!(
                    "[{other}] cannot be changed here: only plugins.sql.enabled and plugins.ppl.enabled; use PUT /_cluster/settings for the rest"
                ),
            ));
        }
    };
    out.insert(target.to_owned(), v.clone());
    Ok(())
}
