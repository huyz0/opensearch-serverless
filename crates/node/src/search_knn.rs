//! `/_plugins/_knn/{stats,warmup,clear_cache}`: the k-NN plugin's node-level
//! calls, answered for this node (docs/specs/knn-plugin-api).
//!
//! Stats are the reader's process-wide `knn` counters, made no request. A
//! warmup opens each shard of the index as a search does and reads its
//! vector files in one prefetch. A clear closes this node's open shards of
//! the index, which returns their `open_indexes` charge; the next search
//! opens afresh.

use std::{collections::BTreeSet, sync::Arc};

use oss_blob::BlobStore;
use oss_reader::knn::stats;
use oss_rest::{JSON, Method, Request, Response, RestError, RouteError, Router};
use serde_json::{Map, Value, json};

use super::{SearchService, open_shard::set_key, send};

/// The parameters these routes take.
const PARAMS: &[&str] = &["timeout"];
const STATS_PARAMS: &[&str] = &["timeout", "nodeId", "stat"];
const CLUSTER_STATS: &[&str] = &["circuit_breaker_triggered", "model_index_status"];

/// The stats a request may name, each with the value of a node that keeps no
/// native graph cache: the Lucene engine's graphs live in the segment files.
fn node_stats(node: &stats::QueryCounts) -> Map<String, Value> {
    let mut m = Map::new();
    let mut put = |name: &str, v: Value| {
        m.insert(name.to_owned(), v);
    };
    for zero in [
        "eviction_count",
        "miss_count",
        "graph_memory_usage",
        "graph_index_requests",
        "graph_index_errors",
        "graph_query_requests",
        "graph_query_errors",
        "hit_count",
        "load_success_count",
        "load_exception_count",
        "total_load_time",
        "script_compilations",
        "script_compilation_errors",
        "script_query_requests",
        "script_query_errors",
        "training_requests",
        "training_errors",
        "training_memory_usage",
    ] {
        put(zero, json!(0));
    }
    put("cache_capacity_reached", json!(false));
    put("graph_memory_usage_percentage", json!(0.0));
    put("training_memory_usage_percentage", json!(0.0));
    put("indexing_from_model_degraded", json!(false));
    put("indices_in_cache", json!({}));
    put("faiss_initialized", json!(false));
    put("nmslib_initialized", json!(false));
    put(
        "lucene_initialized",
        json!(
            node.top_k.queries > 0 || node.min_score.queries > 0 || node.max_distance.queries > 0
        ),
    );
    for (name, filtered, counts) in [
        (
            "knn_query_requests",
            "knn_query_with_filter_requests",
            node.top_k,
        ),
        (
            "min_score_query_requests",
            "min_score_query_with_filter_requests",
            node.min_score,
        ),
        (
            "max_distance_query_requests",
            "max_distance_query_with_filter_requests",
            node.max_distance,
        ),
    ] {
        put(name, json!(counts.queries));
        put(filtered, json!(counts.filtered));
    }
    m
}

fn selectors(raw: &str) -> impl Iterator<Item = &str> + Clone {
    raw.trim_end_matches(',').split_terminator(',')
}

fn matches_node(pattern: &str, name: &str) -> bool {
    let Some((prefix, rest)) = pattern.split_once('*') else {
        return pattern == name;
    };
    let (middle, suffix) = rest.rsplit_once('*').unwrap_or(("", rest));
    let Some(mut remaining) = name
        .strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(suffix))
    else {
        return false;
    };
    for part in middle.split('*') {
        let Some((_, tail)) = remaining.split_once(part) else {
            return false;
        };
        remaining = tail;
    }
    true
}

impl<S: BlobStore + 'static> SearchService<S> {
    /// `GET /_plugins/_knn[/{nodeId}]/stats[/{stat}]`.
    fn knn_stats(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let stat = req.path_param("stat").or_else(|| req.param("stat"));
        let stat = stat.as_deref().unwrap_or("");
        let names = selectors(stat);
        let all = stat.is_empty()
            || (names.clone().next().is_some() && names.clone().all(|name| name == "_all"));
        let mut stats = node_stats(&stats::by_mode());
        if !all {
            if names.clone().any(|name| name == "_all") {
                let path = oss_rest::decode_component(req.raw_path(), false)?;
                // ALLOC: error path; one message bounded by the request path.
                return Err(RestError::illegal_argument(format!(
                    "Request {path} contains _all and individual stats"
                )));
            }
            let known = |name: &str| stats.contains_key(name) || CLUSTER_STATS.contains(&name);
            if names.clone().any(|name| !known(name)) {
                req.body().reserve(stat.len().saturating_mul(64))?;
                // ALLOC: one borrowed entry per invalid selector, reserved above.
                let invalid: BTreeSet<_> = names.clone().filter(|name| !known(name)).collect();
                // ALLOC: at most one entry per supported node or cluster stat.
                let valid: Vec<_> = stats
                    .keys()
                    .map(String::as_str)
                    .chain(CLUSTER_STATS.iter().copied())
                    .filter(|candidate| names.clone().any(|name| name == *candidate))
                    .collect();
                let path = oss_rest::decode_component(req.raw_path(), false)?;
                return Err(oss_rest::unrecognized_names(
                    &path,
                    "stat",
                    &invalid,
                    valid.iter().copied(),
                ));
            }
        }
        let selected = |name: &str| all || names.clone().any(|stat| stat == name);
        stats.retain(|name, _| selected(name));
        let node = req.path_param("nodeId").or_else(|| req.param("nodeId"));
        let node = node.as_deref().unwrap_or("");
        let local = node.trim_end_matches(',').is_empty()
            || selectors(node)
                .any(|name| matches!(name, "_local" | "_all") || matches_node(name, &self.node_id));
        let count = usize::from(local);
        // ALLOC: one response with a fixed set of stats and at most one node.
        let mut body = json!({
            "_nodes": {"total": count, "successful": count, "failed": 0},
            "cluster_name": "opensearch",
            "nodes": if local { json!({ self.node_id.as_str(): stats }) } else { json!({}) },
        });
        if selected("circuit_breaker_triggered") {
            body["circuit_breaker_triggered"] = json!(false);
        }
        if selected("model_index_status") {
            body["model_index_status"] = Value::Null;
        }
        resp.send(200, JSON, body.to_string().as_bytes())
    }

    /// The shards of each index of the `{index}` list, opened.
    fn knn_shards(
        &self,
        req: &Request<'_>,
    ) -> Result<Vec<(String, u32)>, Box<oss_reader::failure::SearchError>> {
        let names = req.path_param("index").unwrap_or_default();
        let mut out = Vec::new();
        for index in names.split(',').filter(|n| !n.is_empty()) {
            self.open(index, 0)?;
            // The live units of a shard mode, never a retired one.
            let shards = self
                .lock()
                .peek(&set_key(index, 0))
                .map_or_else(|| vec![0], |held| held.shard.meta.live_shards());
            out.extend(shards.into_iter().map(|shard| (index.to_owned(), shard)));
        }
        Ok(out)
    }

    /// `GET /_plugins/_knn/warmup/{index}`.
    fn knn_warmup(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let shards = match self.knn_shards(req) {
            Ok(shards) => shards,
            Err(e) => return send(resp, &e),
        };
        let mut ok = 0_usize;
        for (index, shard) in &shards {
            if self.open(index, *shard).is_ok() {
                let held = self.lock().peek(&set_key(index, *shard)).map(Arc::clone);
                if let Some(held) = held {
                    oss_reader::vector_warm::warm(&held.shard);
                    ok = ok.saturating_add(1);
                }
            }
        }
        shards_body(resp, shards.len(), ok)
    }

    /// `POST /_plugins/_knn/clear_cache/{index}`, with GET kept for earlier clients.
    fn knn_clear(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let shards = match self.knn_shards(req) {
            Ok(shards) => shards,
            Err(e) => return send(resp, &e),
        };
        // Taken out under the lock, dropped after it: a closed shard's
        // engine state and charge go with the last handle.
        let closed: Vec<_> = {
            let mut set = self.lock();
            shards
                .iter()
                .filter_map(|(index, shard)| set.release(&set_key(index, *shard)))
                .collect()
        };
        drop(closed);
        shards_body(resp, shards.len(), shards.len())
    }
}

fn shards_body(resp: &mut Response<'_>, total: usize, ok: usize) -> Result<(), RestError> {
    let body =
        json!({"_shards": {"total": total, "successful": ok, "failed": total.saturating_sub(ok)}});
    resp.send(200, JSON, body.to_string().as_bytes())
}

/// The routes of the plugin's node-level calls.
///
/// # Errors
///
/// A route registered twice.
pub fn routes<S: BlobStore + 'static>(
    router: Router,
    service: &Arc<SearchService<S>>,
) -> Result<Router, RouteError> {
    router.mount_for("knn", |mut router| {
        for path in [
            "/_plugins/_knn/stats",
            "/_plugins/_knn/stats/{stat}",
            "/_plugins/_knn/{nodeId}/stats",
            "/_plugins/_knn/{nodeId}/stats/{stat}",
        ] {
            let service = Arc::clone(service);
            router = router.route(
                Method::Get,
                path,
                STATS_PARAMS,
                move |q: &mut Request<'_>, r: &mut Response<'_>| service.knn_stats(q, r),
            )?;
        }
        let warm = Arc::clone(service);
        let clear = Arc::clone(service);
        let clear_post = Arc::clone(service);
        router
            .route(
                Method::Get,
                "/_plugins/_knn/warmup/{index}",
                PARAMS,
                move |q: &mut Request<'_>, r: &mut Response<'_>| warm.knn_warmup(q, r),
            )?
            .route(
                Method::Post,
                "/_plugins/_knn/clear_cache/{index}",
                PARAMS,
                move |q: &mut Request<'_>, r: &mut Response<'_>| clear_post.knn_clear(q, r),
            )?
            .route(
                Method::Get,
                "/_plugins/_knn/clear_cache/{index}",
                PARAMS,
                move |q: &mut Request<'_>, r: &mut Response<'_>| clear.knn_clear(q, r),
            )
    })
}
