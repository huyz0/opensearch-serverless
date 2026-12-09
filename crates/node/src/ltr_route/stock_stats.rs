//! The stock plugin's own stats routes: `GET /_plugins/_ltr[/{node}]/stats
//! [/{stat}]` and the legacy `GET /_ltr/_cachestats`.

use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::stats::{STATS, counts};
use super::{LtrService, index_name};
use crate::route_util::refuse;

/// The cluster name stats answer under (the one every route here reports).
const CLUSTER: &str = "opensearch";

fn pair(bytes: usize, count: usize) -> Value {
    json!({"ram": bytes, "count": count})
}

/// `total`, `features`, `featuresets` and `models` of a cache's holdings.
fn kinds((models, sets): ((usize, usize), (usize, usize))) -> Value {
    let total = (
        models.0.saturating_add(sets.0),
        models.1.saturating_add(sets.1),
    );
    json!({
        "total": pair(total.1, total.0),
        "features": pair(0, 0),
        "featuresets": pair(sets.1, sets.0),
        "models": pair(models.1, models.0),
    })
}

impl LtrService {
    /// `GET /_plugins/_ltr[/{node}]/stats[/{stat}]`: the node filter takes
    /// `_local`, `_all` or a list of ids; a stat is a list of names, and one
    /// the plugin does not know is a 400.
    pub(crate) fn plugin_stats(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let wanted: Option<Vec<String>> = req
            .path_param("stat")
            .map(|s| s.split(',').map(str::to_owned).collect());
        if let Some(bad) = wanted
            .iter()
            .flatten()
            .find(|s| !STATS.contains(&s.as_str()))
        {
            return Err(refuse(
                400,
                "illegal_argument_exception",
                // ALLOC: error path; one message.
                format!(
                    "request [{}] contains unrecognized stat: [{bad}] -> did you mean [{bad}]?",
                    req.raw_path()
                ),
            ));
        }
        let want = |name: &str| wanted.as_ref().is_none_or(|w| w.iter().any(|s| s == name));
        let here = req.path_param("node").is_none_or(|n| {
            n.split(',')
                .any(|id| matches!(id, "_local" | "_all") || id == self.node_id)
        });
        let total = usize::from(here);
        let mut body = Map::new();
        body.insert(
            "_nodes".to_owned(),
            json!({"total": total, "successful": total, "failed": 0}),
        );
        body.insert("cluster_name".to_owned(), json!(CLUSTER));
        if want("stores") {
            body.insert("stores".to_owned(), Value::Object(self.store_sizes(req)?));
        }
        if want("status") {
            body.insert("status".to_owned(), json!("green"));
        }
        let mut nodes = Map::new();
        if here {
            let needs_cache =
                want("cache") || want("request_total_count") || want("request_error_count");
            let stats = if needs_cache {
                self.cache()?.stats()
            } else {
                Default::default()
            };
            let mut node = Map::new();
            if want("cache") {
                node.insert(
                    "cache".to_owned(),
                    json!({
                        "feature": counts(Default::default()),
                        "featureset": counts(stats.featureset),
                        "model": counts(stats.model),
                    }),
                );
            }
            if want("request_total_count") {
                node.insert("request_total_count".to_owned(), json!(stats.requests));
            }
            if want("request_error_count") {
                node.insert("request_error_count".to_owned(), json!(stats.errors));
            }
            nodes.insert(self.node_id.clone(), Value::Object(node));
        }
        body.insert("nodes".to_owned(), Value::Object(nodes));
        resp.send(200, JSON, Value::Object(body).to_string().as_bytes())
    }

    /// `GET /_ltr/_cachestats`: what this node's cache holds, in all and per
    /// store with anything cached.
    pub(crate) fn cache_stats(
        &self,
        _req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let held = self.cache()?.by_store();
        let (mut models, mut sets) = ((0_usize, 0_usize), (0_usize, 0_usize));
        let mut stores = Map::new();
        for (store, [m, s]) in &held {
            models = (models.0.saturating_add(m.0), models.1.saturating_add(m.1));
            sets = (sets.0.saturating_add(s.0), sets.1.saturating_add(s.1));
            stores.insert(index_name(store), kinds((*m, *s)));
        }
        let all = kinds((models, sets));
        let body = json!({
            "_nodes": {"total": 1, "successful": 1, "failed": 0},
            "cluster_name": CLUSTER,
            "all": all,
            "stores": stores,
            "nodes": {self.node_id.as_str(): {
                "name": self.node_id, "hostname": self.node_id, "stats": all}},
        });
        resp.send(200, JSON, body.to_string().as_bytes())
    }
}
