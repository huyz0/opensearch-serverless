//! `GET /_resolve/index/{index}`: the indices, aliases and data streams a
//! name, a list or a prefix pattern stands for.
//!
//! Follows `RestResolveIndexAction` and `ResolveIndexAction`
//! (server/src/main/java/org/opensearch/action/admin/indices/resolve/) at
//! huyz0/OpenSearch@49f238ed for the answer: `indices` (each with its
//! `aliases`, `attributes` and the `data_stream` it backs), `aliases` (each
//! with its `indices`) and `data_streams` (each with its `backing_indices`
//! and `timestamp_field`), every list sorted by name. A name is read as
//! `_cat/indices` reads it: a name, a comma list, or a pattern with one
//! trailing `*` (`*` and `_all` are the empty prefix), matched by one
//! capped listing of the names and refused past 100 matches a request.
//! Any other wildcard, an exclusion and a remote cluster's name are
//! refused before any request. Dashboards calls this as a user types an
//! index pattern, so a pattern costs a listing only while someone types.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use oss_format::{AliasRecord, IndexRecord};
use oss_meta::{DescriptorStore, MetaError, Target};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use serde_json::{Value, json};

use crate::route_util::refuse;

/// The most names the patterns of one request may match. Each match is a
/// descriptor GET, and Dashboards sends a pattern on every keystroke, so the
/// cap is a tenth of `_cat/indices`'s: a short prefix over a large tenant is
/// refused and the next keystroke narrows it.
const PATTERN_CAP: usize = 100;

/// The most names one request may list.
const NAMES_CAP: usize = 100;

/// The buffer a descriptor is read through: the most an index record is.
const DESCRIPTOR_BUFFER: usize = 1 << 20;

/// What the route takes.
const PARAMS: &[&str] = &["expand_wildcards"];

/// One index of the answer: its aliases and the data stream it backs.
#[derive(Default)]
struct Entry {
    closed: bool,
    aliases: Vec<String>,
    data_stream: Option<String>,
}

/// What an alias's register says, read once a request.
#[derive(Clone)]
enum Named {
    Alias(Vec<String>),
    Stream(Vec<String>, Option<String>),
    Other,
}

/// Serves `_resolve/index` over the descriptors.
pub struct ResolveService {
    descriptors: DescriptorStore,
}

fn unavailable(e: &MetaError) -> RestError {
    match e {
        // ALLOC: error path; the refusal's words.
        MetaError::TooManyMatches { .. } => refuse(400, "too_many_indices", e.to_string()),
        // ALLOC: error path; the failure's words.
        _ => refuse(503, "metadata_unavailable", e.to_string()),
    }
}

/// The refusal of a request whose patterns match more than [`PATTERN_CAP`].
fn too_many(prefix: &str) -> RestError {
    unavailable(&MetaError::TooManyMatches {
        // ALLOC: error path; the prefix for the refusal's words.
        prefix: prefix.to_owned(),
        cap: PATTERN_CAP,
    })
}

/// Whether wildcard matching includes open and closed indices respectively.
fn expands(value: Option<&str>) -> Result<(bool, bool), RestError> {
    let mut open = false;
    let mut closed = false;
    let value = value.unwrap_or("open");
    for part in value.split(',').map(str::trim) {
        match part {
            "open" => open = true,
            "closed" => closed = true,
            "all" => (open, closed) = (true, true),
            "hidden" | "none" => {}
            other => {
                return Err(RestError::illegal_argument(format!(
                    "No enum constant org.opensearch.action.support.IndicesOptions.WildcardStates.{}",
                    other.to_ascii_uppercase()
                )));
            }
        }
    }
    Ok((open, closed))
}

/// The names `expression` stands for, in order, and whether each came from a
/// pattern; refused before any request for a form this does not serve.
fn names(expression: &str) -> Result<Vec<(String, Option<String>)>, RestError> {
    // ALLOC: one entry a listed name, at most NAMES_CAP.
    let mut out: Vec<(String, Option<String>)> = Vec::new();
    for name in expression.split(',').map(str::trim) {
        if name.is_empty() {
            continue;
        }
        if out.len() >= NAMES_CAP {
            return Err(RestError::illegal_argument(format!(
                "at most {NAMES_CAP} names may be resolved at once"
            )));
        }
        let name = if name == "_all" { "*" } else { name };
        if name.contains(':') {
            return Err(refuse(
                501,
                "not_implemented",
                format!("[{name}] names a remote cluster, which this cluster does not reach"),
            ));
        }
        if name.starts_with('-') {
            return Err(RestError::illegal_argument(format!(
                "an exclusion is not supported, and [{name}] is one"
            )));
        }
        match name.strip_suffix('*') {
            Some(prefix) if !prefix.contains(['*', '?']) => {
                // ALLOC: one prefix a pattern.
                out.push((String::new(), Some(prefix.to_owned())));
            }
            _ if name.contains(['*', '?']) => {
                return Err(RestError::illegal_argument(format!(
                    "only a trailing-wildcard pattern is supported, and [{name}] is not one"
                )));
            }
            // ALLOC: one name a listed name.
            _ => out.push((name.to_owned(), None)),
        }
    }
    Ok(out)
}

/// What alias record `a` stands for.
fn of_alias(a: &AliasRecord<'_>) -> Named {
    // ALLOC: the members' names, bounded by the alias record.
    let members = a.indices.iter().map(|m| m.to_string()).collect();
    if a.data_stream {
        Named::Stream(members, a.timestamp_field.as_deref().map(str::to_owned))
    } else {
        Named::Alias(members)
    }
}

/// What `name`'s register holds; `None` for a name no index can have, which
/// stock treats as a missing index.
fn read<'b>(
    descriptors: &DescriptorStore,
    name: &str,
    buf: &'b mut [u8],
) -> Result<Option<Target<'b>>, RestError> {
    match descriptors.resolve(name, buf) {
        Ok(found) => Ok(Some(found.target)),
        Err(MetaError::InvalidName(_)) => Ok(None),
        Err(e) => Err(unavailable(&e)),
    }
}

impl ResolveService {
    /// A service over `descriptors`.
    #[must_use]
    pub fn new(descriptors: DescriptorStore) -> Self {
        Self { descriptors }
    }

    /// What alias `name` stands for, read once a request.
    fn named(
        &self,
        name: &str,
        buf: &mut [u8],
        seen: &mut HashMap<String, Named>,
    ) -> Result<Named, RestError> {
        if let Some(known) = seen.get(name) {
            return Ok(known.clone());
        }
        let found = match read(&self.descriptors, name, buf)? {
            Some(Target::Alias(a)) => of_alias(&a),
            _ => Named::Other,
        };
        // ALLOC: one entry an alias named, bounded by the answer.
        seen.insert(name.to_owned(), found.clone());
        Ok(found)
    }

    /// The index `record`'s entry: each alias hint checked against the
    /// alias's own record.
    fn entry(
        &self,
        record: &IndexRecord<'_>,
        buf: &mut [u8],
        seen: &mut HashMap<String, Named>,
    ) -> Result<Entry, RestError> {
        // ALLOC: the hints' names, a handful.
        let hints: Vec<String> = record.aliased_by.iter().map(|a| a.to_string()).collect();
        let name = record.name.to_string();
        let mut entry = Entry::default();
        for hint in hints {
            match self.named(&hint, buf, seen)? {
                Named::Alias(members) if members.contains(&name) => {
                    entry.aliases.push(hint);
                }
                Named::Stream(members, _) if members.contains(&name) => {
                    entry.data_stream = Some(hint);
                }
                _ => {}
            }
        }
        entry.aliases.sort_unstable();
        Ok(entry)
    }

    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let expression = req.path_param("index").unwrap_or_default();
        let (open, closed) = expands(req.param("expand_wildcards").as_deref())?;
        let asked = names(&expression)?;
        req.body().reserve(DESCRIPTOR_BUFFER.saturating_mul(2))?;
        // ALLOC: two buffers a request, DESCRIPTOR_BUFFER each, reserved
        // above: one for the name resolved, one for its aliases.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        let mut alias_buf = vec![0u8; DESCRIPTOR_BUFFER];
        // ALLOC: one entry a name or match, bounded by NAMES_CAP plus PATTERN_CAP a request.
        let mut order: Vec<String> = Vec::new();
        // ALLOC: one entry per explicitly named target, at most NAMES_CAP.
        let mut explicit = HashSet::new();
        let mut listed: HashSet<String> = HashSet::new();
        let mut matches = 0usize;
        for (name, prefix) in asked {
            match prefix {
                Some(prefix) => {
                    if !open && !closed {
                        continue;
                    }
                    // One cap for the request, however many patterns share it.
                    let left = PATTERN_CAP.saturating_sub(matches);
                    if left == 0 {
                        return Err(too_many(&prefix));
                    }
                    let matched = match self.descriptors.names_with_prefix(&prefix, left) {
                        Ok(matched) => matched,
                        // A prefix no name can begin with matches nothing.
                        Err(MetaError::InvalidName(_)) => continue,
                        Err(MetaError::TooManyMatches { .. }) => return Err(too_many(&prefix)),
                        Err(e) => return Err(unavailable(&e)),
                    };
                    matches = matches.saturating_add(matched.len());
                    for m in matched {
                        if listed.insert(m.clone()) {
                            order.push(m);
                        }
                    }
                }
                None => {
                    explicit.insert(name.clone());
                    if listed.insert(name.clone()) {
                        order.push(name);
                    }
                }
            }
        }
        let mut seen: HashMap<String, Named> = HashMap::new();
        // ALLOC: the answer's entries, bounded by the names above.
        let mut indices: BTreeMap<String, Entry> = BTreeMap::new();
        let mut aliases: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut streams: BTreeMap<String, (Vec<String>, Option<String>)> = BTreeMap::new();
        for name in order {
            // An alias an index's hint already read is not read again.
            let known = match seen.get(&name) {
                Some(n @ (Named::Alias(..) | Named::Stream(..))) => n.clone(),
                _ => match read(&self.descriptors, &name, &mut buf)? {
                    Some(Target::Index(record)) => {
                        let is_closed = crate::cat_route::is_closed(&record);
                        if !explicit.contains(&name) && !(if is_closed { closed } else { open }) {
                            continue;
                        }
                        let mut entry = self.entry(&record, &mut alias_buf, &mut seen)?;
                        entry.closed = is_closed;
                        indices.insert(record.name.to_string(), entry);
                        continue;
                    }
                    Some(Target::Alias(a)) => {
                        let found = of_alias(&a);
                        // ALLOC: one entry an alias named, bounded by the answer.
                        seen.insert(name.clone(), found.clone());
                        found
                    }
                    // Stock skips a name it cannot find, asked or matched.
                    Some(Target::Absent) | None => continue,
                },
            };
            if !open && !explicit.contains(&name) {
                continue;
            }
            let alias = name;
            match known {
                Named::Alias(mut members) => {
                    members.sort_unstable();
                    aliases.insert(alias, members);
                }
                Named::Stream(members, field) => {
                    streams.insert(alias, (members, field));
                }
                Named::Other => {}
            }
        }
        let body = json!({
            "indices": indices.into_iter().map(|(name, e)| {
                let state = if e.closed { "closed" } else { "open" };
                let mut v = json!({"name": name, "attributes": [state]});
                if !e.aliases.is_empty() {
                    v["aliases"] = json!(e.aliases);
                }
                if let Some(stream) = e.data_stream {
                    v["data_stream"] = json!(stream);
                }
                v
            }).collect::<Vec<Value>>(),
            "aliases": aliases.into_iter().map(|(name, members)| {
                json!({"name": name, "indices": members})
            }).collect::<Vec<Value>>(),
            "data_streams": streams.into_iter().map(|(name, (members, field))| {
                json!({
                    "name": name,
                    "backing_indices": members,
                    "timestamp_field": field.unwrap_or_else(|| "@timestamp".to_owned()),
                })
            }).collect::<Vec<Value>>(),
        });
        resp.send(200, JSON, body.to_string().as_bytes())
    }
}

/// Registers `GET /_resolve/index/{index}`.
///
/// # Errors
///
/// The route registered twice.
pub fn routes(router: Router, service: Arc<ResolveService>) -> Result<Router, RouteError> {
    router.route(
        Method::Get,
        "/_resolve/index/{index}",
        PARAMS,
        move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
    )
}

/// Registers the route over the descriptors under the deployment's base.
pub(crate) fn mount(
    router: Router,
    store: &Arc<dyn oss_blob::BlobStore>,
    config: &crate::assemble::Config,
) -> Result<Router, crate::assemble::AssembleError> {
    let descriptors = config
        .registers
        .descriptors(Arc::clone(store), &config.base, config.delete_mode)
        .map_err(|e| crate::assemble::AssembleError::Store(e.to_string()))?;
    routes(router, Arc::new(ResolveService::new(descriptors)))
        .map_err(crate::assemble::AssembleError::Route)
}
