//! Root metadata reads with an exclusive cursor in raw descriptor order.
use super::{IndexService, get, refuse};
use crate::route_util::catalog_page::Cursor;
use oss_doc::mapping::json::write_str;
use oss_format::IndexRecord;
use oss_meta::Target;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use std::sync::Arc;

#[derive(Clone, Copy)]
enum View {
    Mapping,
    Fields,
    Settings,
}

pub(super) fn routes(
    mut router: Router,
    service: &Arc<IndexService>,
) -> Result<Router, RouteError> {
    for (path, view) in [
        ("/_mapping", View::Mapping),
        ("/_mappings", View::Mapping),
        ("/_mapping/field/{fields}", View::Fields),
        ("/_mappings/field/{fields}", View::Fields),
        ("/_settings", View::Settings),
        ("/_settings/{name}", View::Settings),
    ] {
        let service = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            &[
                "size",
                "next_token",
                "include_defaults",
                "flat_settings",
                "local",
            ],
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.catalog(req, resp, view),
        )?;
    }
    Ok(router)
}

fn settings(
    record: &IndexRecord<'_>,
    only: Option<&str>,
    flat: bool,
    with_defaults: bool,
) -> Result<Option<String>, RestError> {
    // ALLOC: stored settings and a bounded projection of registered defaults.
    let values = get::settings_of(record).map_err(|e| refuse(500, "index_lookup_failure", e))?;
    let wanted = |k: &str| only.is_none_or(|selector| get::wanted_key(k, selector));
    let chosen: Vec<_> = values
        .iter()
        .filter(|(k, _)| wanted(k))
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let defaults: Vec<_> = if with_defaults {
        get::defaults()
            .iter()
            .filter(|(k, _)| !values.contains_key(k) && wanted(k))
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    } else {
        Vec::new()
    };
    if chosen.is_empty() && defaults.is_empty() {
        return Ok(None);
    }
    let mut row = String::from("{\"settings\":");
    get::write_settings(&mut row, &chosen, flat);
    if with_defaults {
        row.push_str(",\"defaults\":");
        get::write_settings(&mut row, &defaults, flat);
    }
    row.push('}');
    Ok(Some(row))
}

impl IndexService {
    fn catalog(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        view: View,
    ) -> Result<(), RestError> {
        let page = Cursor::read(req)?;
        let after = match page.after.as_deref() {
            None => None,
            Some(value) => Some(
                value
                    .strip_prefix("0:")
                    .ok_or_else(|| RestError::illegal_argument("invalid index next_token"))?,
            ),
        };
        let (flat, defaults) = get::read_options(req)?;
        let fields = req.path_param("fields").map(|v| v.into_owned());
        let only = req.path_param("name").map(|v| v.into_owned());
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one descriptor buffer reused for the page.
        let mut buf = vec![0; self.buffer_bytes];
        let (names, next, _) = self
            .descriptors
            .raw_names_after("", after, page.size)
            .map_err(|e| refuse(500, "index_lookup_failure", e.to_string()))?;
        // ALLOC: raw keys and framing covered by the cursor, each row charged below.
        let mut out = String::from("{\"next_token\":");
        if let Some(after) = next {
            // ALLOC: tag even an empty suffix so it differs from the initial position.
            write_str(&mut out, &page.token(&format!("0:{after}")));
        } else {
            out.push_str("null");
        }
        out.push_str(",\"indices\":{");
        let mut first = true;
        for name in names {
            let (_, target) = self.held(&name, &mut buf)?;
            let Target::Index(record) = target else {
                continue;
            };
            let mapping = record.mapping.as_deref().unwrap_or("{}");
            let row = match view {
                View::Mapping => {
                    req.body().reserve(mapping.len().saturating_mul(4))?;
                    format!("{{\"mappings\":{mapping}}}")
                }
                View::Fields => {
                    let value = Self::field_entry(
                        req,
                        mapping,
                        fields.as_deref().unwrap_or_default(),
                        defaults,
                    )?;
                    serde_json::to_string(&value)
                        .map_err(|e| refuse(500, "mapping_failure", e.to_string()))?
                }
                View::Settings => {
                    req.body().reserve(
                        record
                            .settings
                            .len()
                            .saturating_mul(64)
                            .saturating_add(if defaults { 512 << 10 } else { 8 << 10 }),
                    )?;
                    let Some(row) = settings(&record, only.as_deref(), flat, defaults)? else {
                        continue;
                    };
                    row
                }
            };
            req.body().reserve(row.len().saturating_mul(3))?;
            if !first {
                out.push(',');
            }
            first = false;
            write_str(&mut out, &record.name);
            out.push(':');
            out.push_str(&row);
        }
        out.push_str("}}");
        resp.send(200, JSON, out.as_bytes())
    }
}
