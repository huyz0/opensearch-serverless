//! `GET|HEAD /_template[/{name}]` and `GET /_cat/templates[/{name}]`, as
//! clients and Dashboards ask for them.
//!
//! With index templates on, legacy (`_template`) templates are stored and
//! served by [`super::legacy_store`]; with them off a legacy get answers
//! what stock answers when there are none: `{}`, with 404 when a name was
//! given. `_cat/templates` draws the legacy templates, then the composable
//! ones, from the template set's cached snapshot; with templates off it
//! draws none.
//!
//! Ported from `RestGetIndexTemplateAction` and `RestTemplatesAction`
//! (server/src/main/java/org/opensearch/rest/action/) at OpenSearch 3.10.0.

use std::sync::Arc;

use oss_coordinator::cat::table::Table;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use serde_json::Value;

use super::TemplateService;
use crate::route_util::{flag, send_table};

/// What a legacy get takes, with nothing to do for any of it.
const GET_PARAMS: &[&str] = &[
    "flat_settings",
    "local",
    "master_timeout",
    "cluster_manager_timeout",
];

/// What a legacy put or delete takes: `create`, and what has nothing to do.
const WRITE_PARAMS: &[&str] = &[
    "create",
    "order",
    "cause",
    "include_type_name",
    "timeout",
    "flat_settings",
    "master_timeout",
    "cluster_manager_timeout",
];

/// What `_cat/templates` takes.
const CAT_PARAMS: &[&str] = &[
    "format",
    "v",
    "h",
    "s",
    "help",
    "local",
    "master_timeout",
    "cluster_manager_timeout",
];

const COLUMNS: [&str; 5] = ["name", "index_patterns", "order", "version", "composed_of"];

/// Stock's other names for the columns.
const ALIASES: &[(&str, &str)] = &[
    ("n", "name"),
    ("t", "index_patterns"),
    ("o", "order"),
    ("p", "order"),
    ("v", "version"),
    ("c", "composed_of"),
];

/// A legacy get: none stored, so `{}`, found only when no name was asked.
fn legacy(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
    let status = if req.path_param("name").is_some() {
        404
    } else {
        200
    };
    let body: &[u8] = if req.method() == Method::Head {
        b""
    } else {
        b"{}"
    };
    resp.send(status, JSON, body)
}

/// A list drawn as stock draws it: `[a, b]`.
fn listed(value: Option<&Value>) -> String {
    let names: Vec<&str> = value
        .and_then(Value::as_array)
        .map(|items| items.iter().filter_map(Value::as_str).collect())
        // ALLOC: none; an empty list.
        .unwrap_or_default();
    // ALLOC: one cell, bounded by the template's names.
    format!("[{}]", names.join(", "))
}

/// A number drawn as it is stored, or `default` when it is absent.
fn number(value: Option<&Value>, default: &str) -> String {
    // ALLOC: one cell.
    value
        .filter(|v| v.is_number())
        .map_or_else(|| default.to_owned(), Value::to_string)
}

fn cat(
    templates: Option<&TemplateService>,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
) -> Result<(), RestError> {
    let pattern = req.path_param("name").map(|n| n.into_owned());
    let mut table = Table::new(COLUMNS).with_aliases(ALIASES);
    if let Some(templates) = templates {
        let mut all = templates.legacy_templates(req)?;
        all.extend(templates.index_templates(req)?);
        for (name, body) in all {
            if pattern
                .as_deref()
                .is_some_and(|p| !oss_doc::mapping::simple_match(p, &name))
            {
                continue;
            }
            let doc: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            table.row([
                name,
                listed(doc.get("index_patterns")),
                number(doc.get("priority"), "0"),
                number(doc.get("version"), ""),
                listed(doc.get("composed_of")),
            ]);
        }
    }
    table
        .shape(req.param("h").as_deref(), req.param("s").as_deref())
        .map_err(RestError::illegal_argument)?;
    let format = req.param("format");
    let answer = table.answer(format.as_deref(), flag(req, "v", false), None);
    send_table(resp, &answer)
}

/// The legacy template gets and `_cat/templates`, over `templates` when
/// index templates are on.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(
    router: Router,
    templates: Option<Arc<TemplateService>>,
) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/_template", "/_template/{name}"] {
        for method in [Method::Get, Method::Head] {
            router = match &templates {
                Some(service) => {
                    let service = Arc::clone(service);
                    router.route(
                        method,
                        path,
                        GET_PARAMS,
                        move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                            service.handle_legacy(req, resp)
                        },
                    )?
                }
                None => router.route(method, path, GET_PARAMS, legacy)?,
            };
        }
    }
    if let Some(service) = &templates {
        for method in [Method::Put, Method::Post, Method::Delete] {
            let service = Arc::clone(service);
            router = router.route(
                method,
                "/_template/{name}",
                WRITE_PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                    service.handle_legacy(req, resp)
                },
            )?;
        }
    }
    for path in ["/_cat/templates", "/_cat/templates/{name}"] {
        let templates = templates.clone();
        router = router.route(
            Method::Get,
            path,
            CAT_PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| {
                cat(templates.as_deref(), req, resp)
            },
        )?;
    }
    Ok(router)
}
