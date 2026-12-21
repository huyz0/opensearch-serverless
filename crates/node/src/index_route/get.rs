//! `GET /{index}`, `GET /{index}/_settings` and `GET /{index}/_settings/{name}`:
//! an index's descriptor rendered as stock OpenSearch renders its metadata.
//!
//! Ported from `serverless/shell/src/main/java/org/opensearch/serverless/indexadmin/IndexDescriptorRendering.java`
//! and the `GET` case of `IndexAdminHandler`, with the settings nested by
//! their dotted names and sorted, as core's `Settings.toXContent` writes
//! them (the shell writes them flat under `index`), and `flat_settings` and
//! `include_defaults` honoured. Each named index costs the one descriptor
//! read a mapping read makes, and `GET /{index}` one register read more for
//! each alias the descriptor says names it.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use oss_coordinator::indices::admin::check_name;
use oss_doc::mapping::json::{Json, parse as parse_json, write_str};
use oss_format::UnitLayoutRecord;
use oss_meta::Target;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use oss_types::settings::{Kind, Registry};

use super::{IndexService, refusal};
use crate::route_util::{refuse, simple_match};
use crate::settings_route::{flat_members, text_of};

/// The query parameters a read accepts; the hints have one answer here.
const PARAMS: &[&str] = &[
    "local",
    "include_defaults",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "master_timeout",
    "cluster_manager_timeout",
    "timeout",
    "wait_for_active_shards",
    "include_type_name",
    "flat_settings",
];

/// The most indices one read may name.
const MAX_NAMES: usize = 100;

/// How many levels a settings object nests before the rest of a name is flat.
const MAX_DEPTH: usize = 64;

/// Which projection of the descriptor a path asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Full,
    Settings,
}

/// The defaults of the index-scoped settings this node defines, for
/// `include_defaults`; empty when the registry is malformed, which the node
/// refuses to assemble with anyway.
pub(super) fn defaults() -> &'static [(String, String)] {
    static DEFAULTS: OnceLock<Vec<(String, String)>> = OnceLock::new();
    DEFAULTS.get_or_init(|| {
        crate::settings::registry()
            .map(|r| index_defaults(&r))
            .unwrap_or_default()
    })
}

/// The default of each index-scoped setting of `registry`, as text.
pub(crate) fn index_defaults(registry: &Registry) -> Vec<(String, String)> {
    // ALLOC: once a process, one entry a registered index setting.
    registry
        .index_scoped()
        .map(|s| (s.key.to_owned(), default_text(s.kind)))
        .collect()
}

/// A setting's default as the text a read shows.
pub(crate) fn default_text(kind: Kind) -> String {
    match kind {
        Kind::Bool { default } => default.to_string(),
        Kind::Int { default, .. } => default.to_string(),
        Kind::Long { default, .. } => default.to_string(),
        Kind::Str { default } | Kind::Choice { default, .. } => default.to_owned(),
    }
}

/// Whether the dotted `key` (with its `index.` prefix) is one `wanted` asks
/// for. Match the full key and keep the shorthand without `index.`.
pub(super) fn wanted_key(key: &str, wanted: &str) -> bool {
    let bare = key.strip_prefix("index.").unwrap_or(key);
    wanted
        .split(',')
        .map(str::trim)
        .any(|name| simple_match(name, key) || simple_match(name, bare))
}

/// Stock RestRequest.paramAsBoolean treats a bare option as true.
fn read_flag(req: &Request<'_>, name: &str) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        Some("" | "true") => Ok(true),
        None | Some("false") => Ok(false),
        Some(s) if s.trim().is_empty() => Ok(false),
        Some(s) => Err(RestError::illegal_argument(format!(
            "Failed to parse value [{s}] as only [true] or [false] are allowed."
        ))),
    }
}

/// Validate the common options even when they cannot change this projection.
pub(super) fn read_options(req: &Request<'_>) -> Result<(bool, bool), RestError> {
    for key in [
        "local",
        "ignore_unavailable",
        "allow_no_indices",
        "include_type_name",
    ] {
        read_flag(req, key)?;
    }
    Ok((
        read_flag(req, "flat_settings")?,
        read_flag(req, "include_defaults")?,
    ))
}

/// The settings a descriptor stands for, by dotted key: what the descriptor
/// records about the index, then what was set on it.
pub(crate) fn settings_of(
    record: &oss_format::IndexRecord<'_>,
) -> Result<BTreeMap<String, String>, String> {
    // ALLOC: one entry a stored setting, bounded by the descriptor.
    let mut out = BTreeMap::new();
    let layout = record
        .unit_layout
        .and_then(|bytes| UnitLayoutRecord::parse(bytes).ok());
    let shards = layout
        .as_ref()
        .map_or(i64::from(record.number_of_shards), |l| {
            i64::from(l.declared_shards)
        });
    out.insert("index.number_of_shards".to_owned(), shards.to_string());
    if let Some(layout) = &layout {
        out.insert(
            "index.serverless.shard_mode".to_owned(),
            layout.mode.setting_value().to_owned(),
        );
    }
    out.insert("index.number_of_replicas".to_owned(), "0".to_owned());
    out.insert("index.uuid".to_owned(), record.uuid.to_string());
    out.insert("index.provided_name".to_owned(), record.name.to_string());
    if record.created_at_millis != 0 {
        out.insert(
            "index.creation_date".to_owned(),
            record.created_at_millis.to_string(),
        );
    }
    if record.created_version_id != 0 {
        out.insert(
            "index.version.created".to_owned(),
            record.created_version_id.to_string(),
        );
    }
    if !record.settings.is_empty() {
        let Json::Obj(top) = parse_json(record.settings).map_err(|e| e.to_string())? else {
            return Err("the stored settings are not an object".to_owned());
        };
        // ALLOC: the stored settings, bounded by the descriptor.
        let mut held = Vec::new();
        flat_members(&top, "", &mut held);
        let mut inferred_routing = false;
        for (key, value) in held {
            let key = if key.starts_with("index.") {
                key
            } else {
                // ALLOC: one key, bounded by the descriptor.
                format!("index.{key}")
            };
            if key == oss_format::SHARED_ROUTING_SHARDS {
                inferred_routing = true;
            } else {
                out.insert(key, text_of(&value));
            }
        }
        if inferred_routing {
            out.remove(oss_format::ROUTING_SHARDS);
        }
    }
    Ok(out)
}

/// Writes `settings` as an object: flat, one field a key, or nested by the
/// dotted names, a key that is also the start of another written flat.
pub(crate) fn write_settings(out: &mut String, settings: &[(&str, &str)], flat: bool) {
    out.push('{');
    if flat {
        for (i, (key, value)) in settings.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            write_str(out, key);
            out.push(':');
            write_str(out, value);
        }
    } else {
        nest(out, settings, 0);
    }
    out.push('}');
}

fn nest(out: &mut String, entries: &[(&str, &str)], depth: usize) {
    // ALLOC: one group a first name, bounded by the settings.
    let mut groups: BTreeMap<&str, Vec<(&str, &str)>> = BTreeMap::new();
    for &(key, value) in entries {
        let head = match key.split_once('.') {
            Some((head, _)) if depth < MAX_DEPTH => head,
            _ => key,
        };
        groups.entry(head).or_default().push((key, value));
    }
    let mut first = true;
    for (head, group) in groups {
        if !first {
            out.push(',');
        }
        first = false;
        if group.iter().any(|(key, _)| *key == head) {
            for (i, (key, value)) in group.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_str(out, key);
                out.push(':');
                write_str(out, value);
            }
            continue;
        }
        write_str(out, head);
        out.push_str(":{");
        // ALLOC: the group's entries with the first name taken off.
        let inner: Vec<(&str, &str)> = group
            .iter()
            .map(|(key, value)| (key.split_once('.').map_or(*key, |(_, rest)| rest), *value))
            .collect();
        nest(out, &inner, depth.saturating_add(1));
        out.push('}');
    }
}

impl IndexService {
    /// `GET /{index}` and the settings reads: each named index, in order.
    fn get_index(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        view: View,
    ) -> Result<(), RestError> {
        let expression = req
            .path_param("index")
            .ok_or_else(|| RestError::illegal_argument("an index is required"))?
            .into_owned();
        let only = req.path_param("name").map(|n| n.into_owned());
        let (flat, with_defaults) = read_options(req)?;
        let names: Vec<&str> = expression.split(',').map(str::trim).collect();
        if names.len() > MAX_NAMES {
            return Err(refuse(
                400,
                "too_many_indices",
                // ALLOC: error path; one message.
                format!("a read may name at most {MAX_NAMES} indices"),
            ));
        }
        for name in &names {
            if name.contains(['*', '?']) || *name == "_all" {
                return Err(refuse(
                    501,
                    "unsupported_index_expression",
                    // ALLOC: error path; one message.
                    format!(
                        "[{name}]: a wildcard or _all is not supported by this read yet; name the indices"
                    ),
                ));
            }
            check_name(name, false).map_err(refusal)?;
        }
        req.body().reserve(self.buffer_bytes)?;
        // ALLOC: one buffer a request, buffer_bytes, reserved above.
        let mut buf = vec![0u8; self.buffer_bytes];
        let mut body = String::from("{");
        let mut written = 0usize;
        for name in names {
            let (_, target) = self.held(name, &mut buf)?;
            let Target::Index(record) = target else {
                return Err(crate::get_route::index_not_found(name));
            };
            let settings =
                settings_of(&record).map_err(|e| refuse(500, "index_lookup_failure", e))?;
            let chosen: Vec<(&str, &str)> = settings
                .iter()
                .filter(|(k, _)| only.as_deref().is_none_or(|w| wanted_key(k, w)))
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let defaults: Vec<(&str, &str)> = if with_defaults {
                defaults()
                    .iter()
                    .filter(|(k, _)| !settings.contains_key(k))
                    .filter(|(k, _)| only.as_deref().is_none_or(|w| wanted_key(k, w)))
                    .map(|(k, v)| (k.as_str(), v.as_str()))
                    .collect()
            } else {
                Vec::new()
            };
            // A settings read leaves out an index none of whose settings it asked for, as core does.
            if view == View::Settings && chosen.is_empty() && defaults.is_empty() {
                continue;
            }
            if written > 0 {
                body.push(',');
            }
            written = written.saturating_add(1);
            write_str(&mut body, &record.name);
            body.push_str(":{");
            if view == View::Full {
                body.push_str("\"aliases\":{");
                let hinted: Vec<String> = record.aliased_by.iter().map(|a| a.to_string()).collect();
                let mut listed = 0usize;
                for alias in hinted {
                    if self.alias_names(&alias, &record.name)? {
                        if listed > 0 {
                            body.push(',');
                        }
                        listed = listed.saturating_add(1);
                        write_str(&mut body, &alias);
                        body.push_str(":{}");
                    }
                }
                body.push_str("},\"mappings\":");
                body.push_str(record.mapping.as_deref().unwrap_or("{}"));
                body.push(',');
            }
            body.push_str("\"settings\":");
            write_settings(&mut body, &chosen, flat);
            if with_defaults {
                body.push_str(",\"defaults\":");
                write_settings(&mut body, &defaults, flat);
            }
            body.push('}');
        }
        body.push('}');
        resp.send(200, JSON, body.as_bytes())
    }

    /// Whether the published record of `alias` names `index`: a hint the
    /// descriptor holds is checked, so an alias that moved on is not listed.
    fn alias_names(&self, alias: &str, index: &str) -> Result<bool, RestError> {
        // ALLOC: one buffer a hinted alias, buffer_bytes.
        let mut buf = vec![0u8; self.buffer_bytes];
        let (_, target) = self.held(alias, &mut buf)?;
        Ok(match target {
            Target::Alias(record) => {
                !record.data_stream && record.indices.iter().any(|i| i == index)
            }
            Target::Index(_) | Target::Absent => false,
        })
    }
}

/// Registers the read routes on `router`.
pub(super) fn routes(router: Router, service: &Arc<IndexService>) -> Result<Router, RouteError> {
    let mut router = router;
    for (path, view) in [
        ("/{index}", View::Full),
        ("/{index}/_settings", View::Settings),
        ("/{index}/_settings/{name}", View::Settings),
        ("/{index}/_setting/{name}", View::Settings),
    ] {
        let read = Arc::clone(service);
        router = router.route(
            Method::Get,
            path,
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| read.get_index(req, resp, view),
        )?;
    }
    Ok(router)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wanted_name_matches_with_or_without_the_prefix_and_by_a_trailing_star() {
        assert!(wanted_key("index.number_of_shards", "number_of_shards"));
        assert!(wanted_key(
            "index.number_of_shards",
            "index.number_of_shards"
        ));
        assert!(wanted_key("index.blocks.write", "x,index.blocks.*"));
        assert!(!wanted_key("index.uuid", "number_*"));
    }

    #[test]
    fn settings_nest_by_their_names_and_a_key_that_starts_another_stays_flat() {
        let mut out = String::new();
        write_settings(
            &mut out,
            &[
                ("index.a", "1"),
                ("index.b.c", "2"),
                ("index.b.d", "3"),
                ("x", "4"),
                ("x.y", "5"),
            ],
            false,
        );
        assert_eq!(
            out,
            r#"{"index":{"a":"1","b":{"c":"2","d":"3"}},"x":"4","x.y":"5"}"#
        );
        let mut flat = String::new();
        write_settings(&mut flat, &[("index.a", "1")], true);
        assert_eq!(flat, r#"{"index.a":"1"}"#);
    }
}
