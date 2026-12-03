//! `GET|POST /{index}/_search_shards` and `/_search_shards`: the shards a
//! search of the indices would visit.
//!
//! Follows `RestClusterSearchShardsAction` and
//! `ClusterSearchShardsResponse#toXContent` (server/src/main/java/org/opensearch/)
//! at OpenSearch 3.10.0 ([search-shards](../../../docs/specs/search-shards/SPEC.md)).
//! No node holds a shard here: any node reads any shard from the store, so
//! every live shard is a started primary on no node and `nodes` is empty, as
//! `_cluster/state` draws the routing table. The indices are read from their
//! descriptors as `_cat/indices` reads them; no shard is opened.

use std::io::Write;
use std::sync::Arc;

use oss_cluster::routing::{DocumentRouting, IndexRouting, UnitLayout, search_routings};
use oss_format::{ClusterSettings, IndexRecord, Setting};
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router, write_json_str};

use crate::cat_route::{CatService, DESCRIPTOR_BUFFER};
use crate::route_util::{flag, refuse};
use crate::search::uri_query::route::preferred;

/// What the route takes.
const PARAMS: &[&str] = &[
    "routing",
    "preference",
    "local",
    "ignore_unavailable",
    "allow_no_indices",
    "expand_wildcards",
];

/// The most shards one answer lists, as `_cluster/state`'s routing table.
const MAX_SHARDS: usize = 5_000;

/// The most bytes one shard's entry and its index's name take, reserved
/// before it is written: the entry's fixed text and a name of 255 bytes.
const SHARD_BYTES: usize = 384;

/// The answer to `_search_shards`.
pub struct SearchShardsService {
    cat: Arc<CatService>,
}

impl SearchShardsService {
    /// The answer over `cat`'s descriptors.
    #[must_use]
    pub fn new(cat: Arc<CatService>) -> Self {
        Self { cat }
    }

    fn handle(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let expression = match req.path_param("index").as_deref() {
            None | Some("_all") => "*".to_owned(),
            Some(names) => names.to_owned(),
        };
        let routing = req.param("routing").map(|r| r.into_owned());
        let values = search_routings(routing.as_deref());
        let shards = preferred(req.param("preference").as_deref())?;
        // Stock's search shards skips a name it cannot find unless told not to.
        let missing_ok = flag(req, "ignore_unavailable", true);
        req.body().reserve(DESCRIPTOR_BUFFER)?;
        // ALLOC: one buffer for the descriptors, reserved above.
        let mut buf = vec![0u8; DESCRIPTOR_BUFFER];
        // ALLOC: one name an index found, bounded by the cat cap a request.
        let mut indices: Vec<String> = Vec::new();
        // ALLOC: one entry a shard listed, at most MAX_SHARDS, each reserved below.
        let mut listed: Vec<(usize, u32)> = Vec::new();
        self.cat
            .each_found(&expression, &mut buf, missing_ok, &mut |record| {
                let at = indices.len();
                let mut ids = visited(record, &values)?;
                if let Some(only) = &shards {
                    ids.retain(|id| only.binary_search(id).is_ok());
                }
                if listed.len().saturating_add(ids.len()) > MAX_SHARDS {
                    return Err(refuse(
                        400,
                        "too_many_shards",
                        // ALLOC: error path; the refusal's words.
                        format!(
                            "these indices have more than {MAX_SHARDS} shards: name fewer \
                             indices, or route to fewer shards"
                        ),
                    ));
                }
                req.body()
                    .reserve(SHARD_BYTES.saturating_mul(ids.len().saturating_add(1)))?;
                // ALLOC: the index's name, reserved above.
                indices.push(record.name.to_string());
                listed.extend(ids.into_iter().map(|id| (at, id)));
                Ok(())
            })?;
        // Stock's shard iterators sort by shard id, then index name
        // (`ShardId.compareTo`).
        listed.sort_by(|a, b| {
            a.1.cmp(&b.1)
                .then_with(|| indices.get(a.0).cmp(&indices.get(b.0)))
        });
        let body = answer(&indices, &listed);
        resp.send(200, JSON, &body)
    }
}

/// The shards a search of `record` visits: each live one, or those the
/// routing `values` route to, as a search plans them
/// (`coordinate_plan::by_routing` over `search_plan::Shape::of`).
///
/// # Errors
///
/// A unit layout that does not parse, which a search refuses too.
fn visited(record: &IndexRecord<'_>, values: &[&str]) -> Result<Vec<u32>, RestError> {
    if let Some(bytes) = record.unit_layout {
        let layout = UnitLayout::parse(bytes).map_err(|e| {
            refuse(
                500,
                "illegal_state_exception",
                // ALLOC: error path; one message.
                format!("the shard layout of [{}] does not parse: {e}", record.name),
            )
        })?;
        let routing = IndexRouting::Units(Arc::new(layout));
        if values.is_empty() {
            return Ok(routing.live_shards());
        }
        return Ok(routing
            .shards_for_search(values)
            .map_or_else(|| routing.live_shards(), |set| set.into_iter().collect()));
    }
    let shards = record.number_of_shards;
    let all = || IndexRouting::live_of(shards, None);
    if shards < 2 || values.is_empty() {
        return Ok(all());
    }
    let settings = ClusterSettings::parse(record.settings).unwrap_or_default();
    let setting = |key: &str, default: u32| match settings.get(key) {
        Some(Setting::Value(text)) => text.trim().parse().unwrap_or(default),
        _ => default,
    };
    let partition = setting("index.routing_partition_size", 1);
    let routing_shards = setting("index.number_of_routing_shards", shards);
    Ok(
        DocumentRouting::legacy_scaled(shards, partition, routing_shards)
            .ok()
            .and_then(|l| l.shards_for_search(values))
            // ALLOC: one id a shard routed to, at most the index's shards.
            .map_or_else(all, |set| set.into_iter().collect()),
    )
}

/// The answer as `ClusterSearchShardsResponse#toXContent` writes it.
fn answer(indices: &[String], listed: &[(usize, u32)]) -> Vec<u8> {
    // ALLOC: the answer, reserved shard by shard above.
    let mut out: Vec<u8> = Vec::with_capacity(
        SHARD_BYTES.saturating_mul(listed.len().saturating_add(indices.len()).saturating_add(1)),
    );
    out.extend_from_slice(b"{\"nodes\":{},\"indices\":{");
    // ALLOC: one reference an index found.
    let mut names: Vec<&String> = indices.iter().collect();
    names.sort();
    names.dedup();
    for (i, name) in names.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        let _ = write_json_str(&mut out, name);
        out.extend_from_slice(b":{}");
    }
    out.extend_from_slice(b"},\"shards\":[");
    for (i, (at, shard)) in listed.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        out.extend_from_slice(
            b"[{\"state\":\"STARTED\",\"primary\":true,\"node\":null,\"relocating_node\":null,\"shard\":",
        );
        let _ = write!(out, "{shard},\"index\":");
        let _ = write_json_str(&mut out, indices.get(*at).map_or("", String::as_str));
        out.extend_from_slice(b"}]");
    }
    out.extend_from_slice(b"]}");
    out
}

/// Registers `GET|POST /_search_shards` and `GET|POST /{index}/_search_shards`.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(router: Router, service: &Arc<SearchShardsService>) -> Result<Router, RouteError> {
    let mut router = router;
    for path in ["/_search_shards", "/{index}/_search_shards"] {
        for method in [Method::Get, Method::Post] {
            let service = Arc::clone(service);
            router = router.route(
                method,
                path,
                PARAMS,
                move |req: &mut Request<'_>, resp: &mut Response<'_>| service.handle(req, resp),
            )?;
        }
    }
    Ok(router)
}
