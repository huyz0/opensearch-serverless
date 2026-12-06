//! Deployment mapping, field mapping and settings projections.

#[path = "metadata/output.rs"]
mod output;

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_coordinator::indices::time_value;
use oss_doc::mapping::simple_match;
use oss_format::IndexRecord;
use oss_mem::{MemoryBudget, Reservation};
use oss_meta::Target;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};

use super::super::mapping_field::project_fields;
use super::{IndexService, defaults, settings_of, write_settings};
use crate::route_util::descriptor_reads::{ReadBudget, reserve, visit_ordered_with_key};
use crate::route_util::descriptor_visibility;
use crate::route_util::index_catalog::{Catalog, Options, SelectionErrors};
use crate::route_util::refuse;

const INVENTORY_BYTES: usize = 8 << 20;

const MAPPINGS: &[&str] = &[
    "index",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "ignore_throttled",
    "local",
    "cluster_manager_timeout",
    "master_timeout",
];
const FIELDS: &[&str] = &[
    "index",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "ignore_throttled",
    "local",
    "fields",
    "include_defaults",
];
const SETTINGS: &[&str] = &[
    "index",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
    "ignore_throttled",
    "local",
    "cluster_manager_timeout",
    "master_timeout",
    "name",
    "include_defaults",
    "flat_settings",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum View {
    Mappings,
    Fields,
    Settings,
}

enum Projection<'a> {
    Mappings,
    Fields {
        fields: &'a [&'a str],
        defaults: bool,
    },
    Settings {
        names: Option<&'a str>,
        defaults: bool,
        flat: bool,
        human: bool,
    },
}

struct Identity {
    key: String,
    uuid: String,
    _storage: Reservation,
}

enum Selected {
    Rendered(Result<output::Json, RestError>),
    Load(Identity),
}

impl Projection<'_> {
    fn project(
        &self,
        record: &IndexRecord<'_>,
        budget: &MemoryBudget,
        remaining: &AtomicUsize,
    ) -> Result<output::Json, RestError> {
        let _settings = reserve(
            budget,
            record
                .settings
                .len()
                .saturating_mul(48)
                .saturating_add(256 << 10),
        )?;
        let mut entry = output::Json::limited(budget, remaining.load(Ordering::Relaxed))?;
        if let Err(error) = crate::metadata_block::check_settings(&record.name, record.settings) {
            return if matches!(self, Self::Fields { .. }) {
                Ok(entry)
            } else {
                Err(error)
            };
        }
        match self {
            Self::Mappings => {
                entry.name(&record.name)?;
                entry.push(b":{\"mappings\":")?;
                entry.push(record.mapping.as_deref().unwrap_or("{}").as_bytes())?;
                entry.push(b"}")?;
            }
            Self::Fields { fields, defaults } => {
                let mapping = record.mapping.as_deref().unwrap_or("{}");
                let _scratch = reserve(
                    budget,
                    mapping.len().saturating_mul(40).saturating_add(256 << 10),
                )?;
                entry.name(&record.name)?;
                entry.push(b":{\"mappings\":{")?;
                let mut first = true;
                project_fields(mapping, fields, *defaults, |name, leaf, definition| {
                    if !first {
                        entry.push(b",")?;
                    }
                    first = false;
                    entry.name(name)?;
                    entry.push(b":{\"full_name\":")?;
                    entry.name(name)?;
                    entry.push(b",\"mapping\":{")?;
                    entry.name(leaf)?;
                    entry.push(b":")?;
                    entry.value(definition)?;
                    entry.push(b"}}")
                })?;
                entry.push(b"}}")?;
            }
            Self::Settings {
                names,
                defaults: include_defaults,
                flat,
                human,
            } => {
                let mut settings = settings_of(record)
                    .map_err(|error| refuse(500, "index_lookup_failure", error))?;
                if *human {
                    add_display_settings(&mut settings);
                }
                // ALLOC: one borrowed pair per stored setting, covered by descriptor scratch.
                let stored: Vec<_> = settings
                    .iter()
                    .filter(|(key, _)| wanted(key, *names))
                    .map(|(key, value)| (key.as_str(), value.as_str()))
                    .collect();
                // ALLOC: a registered default's borrowed pair, within the constant scratch.
                let missing: Vec<_> = if *include_defaults {
                    defaults()
                        .iter()
                        .filter(|(key, _)| !settings.contains_key(key) && wanted(key, *names))
                        .map(|(key, value)| (key.as_str(), value.as_str()))
                        .collect()
                } else {
                    Vec::new()
                };
                if stored.is_empty() && !*include_defaults {
                    return Ok(entry);
                }
                // ALLOC: settings serialization, bounded by the admitted descriptor and registry scratch.
                let mut rendered = String::from(":{\"settings\":");
                write_settings(&mut rendered, &stored, *flat);
                if *include_defaults {
                    rendered.push_str(",\"defaults\":");
                    write_settings(&mut rendered, &missing, *flat);
                }
                rendered.push('}');
                entry.name(&record.name)?;
                entry.push(rendered.as_bytes())?;
            }
        }
        let spent = entry.bytes().len().saturating_add(1);
        remaining
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                left.checked_sub(spent)
            })
            .map_err(|_| output::exhausted())?;
        Ok(entry)
    }
}

pub(super) fn routes(
    mut router: Router,
    service: &Arc<IndexService>,
) -> Result<Router, RouteError> {
    for (path, params, view) in [
        ("/_mapping", MAPPINGS, View::Mappings),
        ("/_mappings", MAPPINGS, View::Mappings),
        ("/_mapping/field/{fields}", FIELDS, View::Fields),
        ("/_settings", SETTINGS, View::Settings),
        ("/_settings/{name}", SETTINGS, View::Settings),
    ] {
        let service = Arc::clone(service);
        router = router.route_with_deferred_query_params(
            Method::Get,
            path,
            params,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| serve(&service, req, resp, view),
        )?;
    }
    Ok(router)
}

fn serve(
    service: &IndexService,
    req: &mut Request<'_>,
    resp: &mut Response<'_>,
    view: View,
) -> Result<(), RestError> {
    let selector_bytes = req
        .raw_path()
        .len()
        .saturating_add(req.raw_query().len())
        .saturating_mul(4);
    req.body()
        .reserve(INVENTORY_BYTES.saturating_add(selector_bytes))?;
    let fields = req.path_param("fields");
    let names = req.path_param("name").or_else(|| req.param("name"));
    let defaults = view != View::Mappings && boolean(req, "include_defaults")?;
    let flat = view == View::Settings && boolean(req, "flat_settings")?;
    let options = Options::from_request(req)?;
    if view == View::Mappings {
        timeout(req)?;
    }
    boolean(req, "local")?;
    if view == View::Settings {
        timeout(req)?;
    }
    req.check_query_params(&[])?;
    // ALLOC: at most 256 borrowed field names, under the selector admission above.
    let fields: Vec<_> = fields
        .as_deref()
        .unwrap_or_default()
        .split(',')
        .filter(|name| !name.is_empty())
        .take(257)
        .collect();
    if fields.len() > 256 {
        return Err(refuse(
            429,
            "circuit_breaking_exception",
            "a field mapping read can select at most 256 expressions",
        ));
    }
    let projection = match view {
        View::Mappings => Projection::Mappings,
        View::Fields => Projection::Fields {
            fields: &fields,
            defaults,
        },
        View::Settings => Projection::Settings {
            names: names.as_deref(),
            defaults,
            flat,
            human: req.param("human").is_some(),
        },
    };
    let errors = SelectionErrors {
        descriptors: "an index metadata read can inspect at most 256 descriptor keys",
        names: "an index metadata read can select at most 256 concrete indices",
        terms: "an index metadata selection can contain at most 64 terms",
    };
    let catalog = Catalog::new(&service.descriptors, service.buffer_bytes, errors);
    let selector = req.param("index");
    let selector = selector
        .as_deref()
        .unwrap_or_default()
        .trim_end_matches(',');
    let discovery = selector.is_empty() || selector == "_all" || selector.contains('*');
    let remaining = AtomicUsize::new(output::MAX_BYTES.saturating_sub(2));
    let selected = catalog.select(req, &options, |key, record, budget| {
        let _scratch = reserve(
            budget,
            descriptor_visibility::scratch_bytes(record.settings),
        )?;
        let hidden = descriptor_visibility::hidden(record.settings)?;
        let row = if discovery {
            let storage = reserve(budget, key.len().saturating_add(record.uuid.len()))?;
            // ALLOC: one admitted lookup key and UUID, retained through selection.
            Selected::Load(Identity {
                key: key.to_owned(),
                uuid: record.uuid.to_string(),
                _storage: storage,
            })
        } else {
            Selected::Rendered(projection.project(record, budget, &remaining))
        };
        Ok(Some((row, hidden)))
    })?;
    let budget = req.body().budget();
    let mut answer = output::Json::new(&budget)?;
    answer.push(b"{")?;
    let mut written = false;
    let mut append = |row: output::Json| -> Result<(), RestError> {
        if !row.bytes().is_empty() {
            if written {
                answer.push(b",")?;
            }
            answer.push(row.bytes())?;
            written = true;
        }
        Ok(())
    };
    // ALLOC: only discovered candidates keep bounded names for the second round.
    let mut load = Vec::new();
    for index in selected {
        match index {
            Selected::Rendered(row) => append(row?)?,
            Selected::Load(identity) => load.push(identity),
        }
    }
    render_discovered(
        service,
        &budget,
        &options,
        &load,
        &projection,
        &remaining,
        append,
    )?;
    answer.push(b"}")?;
    let status = if view == View::Fields && !written && !fields.is_empty() {
        404
    } else {
        200
    };
    resp.send(status, JSON, answer.bytes())
}

fn render_discovered(
    service: &IndexService,
    budget: &MemoryBudget,
    options: &Options,
    selected: &[Identity],
    projection: &Projection<'_>,
    remaining: &AtomicUsize,
    mut append: impl FnMut(output::Json) -> Result<(), RestError>,
) -> Result<(), RestError> {
    // ALLOC: one lookup key and map entry per admitted selected identity.
    let names: Vec<_> = selected.iter().map(|index| index.key.as_str()).collect();
    // ALLOC: one borrowed key and UUID per admitted selected identity.
    let uuids: std::collections::BTreeMap<_, _> = selected
        .iter()
        .map(|index| (index.key.as_str(), index.uuid.as_str()))
        .collect();
    visit_ordered_with_key(
        &service.descriptors,
        &names,
        ReadBudget {
            budget,
            buffer_bytes: service.buffer_bytes,
            decode_headroom: service.buffer_bytes,
        },
        |error| {
            // ALLOC: one diagnostic for the failed record read.
            refuse(500, "index_lookup_failure", error.to_string())
        },
        |key, target| {
            if let Target::Index(record) = target
                && uuids
                    .get(key)
                    .is_some_and(|expected| *expected == record.uuid.as_ref())
            {
                return projection.project(&record, budget, remaining).map(Some);
            }
            if options.ignores_missing() {
                Ok(None)
            } else {
                Err(crate::get_route::index_not_found(key))
            }
        },
        |_, row| {
            if let Some(row) = row {
                append(row)?;
            }
            Ok(())
        },
    )
}

fn boolean(req: &Request<'_>, name: &str) -> Result<bool, RestError> {
    match req.param(name).as_deref() {
        None | Some("false") => Ok(false),
        Some("true" | "") => Ok(true),
        // ALLOC: a diagnostic bounded by the parameter length.
        Some(value) => Err(RestError::illegal_argument(format!(
            "Failed to parse value [{value}] as only [true] or [false] are allowed."
        ))),
    }
}

fn timeout(req: &Request<'_>) -> Result<(), RestError> {
    let manager = req.param("cluster_manager_timeout");
    if let Some(value) = manager.as_deref() {
        time_value::parse(value, "cluster_manager_timeout").map_err(RestError::illegal_argument)?;
    }
    if let Some(value) = req.param("master_timeout").as_deref() {
        if manager.is_some() {
            return Err(refuse(
                400,
                "parse_exception",
                "Please only use one of the request parameters [master_timeout, cluster_manager_timeout].",
            ));
        }
        time_value::parse(value, "master_timeout").map_err(RestError::illegal_argument)?;
    }
    Ok(())
}

fn wanted(key: &str, names: Option<&str>) -> bool {
    names.is_none_or(|names| {
        let names = names.trim_end_matches(',');
        names.is_empty() || names == "_all" || names.split(',').any(|name| simple_match(name, key))
    })
}

fn add_display_settings(settings: &mut BTreeMap<String, String>) {
    for (key, display) in [
        ("index.version.created", "index.version.created_string"),
        ("index.version.upgraded", "index.version.upgraded_string"),
    ] {
        if let Some(version) = settings
            .get(key)
            .and_then(|value| value.parse::<u32>().ok())
        {
            // ALLOC: one fixed key and version string in the admitted settings scratch.
            settings.insert(display.to_owned(), display_version(version));
        }
    }
    if let Some(created) = settings
        .get("index.creation_date")
        .and_then(|value| value.parse::<i64>().ok())
    {
        let mut date = oss_coordinator::snapshot_admin::instant(created);
        if date.ends_with(":00Z") {
            date.truncate(date.len().saturating_sub(4));
            date.push('Z');
        }
        // ALLOC: one fixed key and UTC instant in the admitted settings scratch.
        settings.insert("index.creation_date_string".to_owned(), date);
    }
}

fn display_version(encoded: u32) -> String {
    use std::fmt::Write as _;

    let version = encoded & !0x0800_0000;
    let major = version / 1_000_000;
    let minor = version / 10_000 % 100;
    let revision = version / 100 % 100;
    let build = version % 100;
    // ALLOC: one version string, including its optional build qualifier.
    let mut output = format!("{major}.{minor}.{revision}");
    match build {
        0..=24 => {
            let _ = write!(output, "-alpha{build}");
        }
        25..=49 => {
            let _ = write!(output, "-beta{}", build.saturating_sub(25));
        }
        50..=98 => {
            let _ = write!(output, "-rc{}", build.saturating_sub(50));
        }
        _ => {}
    }
    output
}
