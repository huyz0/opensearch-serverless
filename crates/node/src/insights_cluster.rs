//! `GET /_insights/top_queries` for the whole cluster: this node's records
//! and every other node's, merged (`docs/specs/query-insights-cluster`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use oss_blob::BlobStore;
use oss_rest::RestError;
use oss_transport::actions::insights::InsightsRequest;
use serde_json::{Value, json};

use super::SearchService;
use super::insights::Metric;
use super::insights_merge::{GroupBy, Rank, group, merge, only_trace};
use super::insights_peers::{InsightPeers, LocalInsights, gather};
use super::insights_setting as set;

impl<S: BlobStore + 'static> SearchService<S> {
    /// Installs the peers a cluster-wide answer asks; false if some were
    /// installed already.
    pub fn set_insight_peers(&self, peers: Arc<dyn InsightPeers>) -> bool {
        self.insight_peers.set(peers).is_ok()
    }

    /// The body of the answer: this node's records, or the cluster's when
    /// the setting is on, peers are known and `local` is not asked, grouped
    /// when asked.
    ///
    /// # Errors
    ///
    /// A record this node wrote that cannot be read back.
    pub(super) fn cluster_top(
        &self,
        ask: &InsightsRequest,
        metric: Metric,
        local: bool,
        by: Option<GroupBy>,
    ) -> Result<Vec<u8>, RestError> {
        let mine = self.local_body(ask, metric);
        self.cluster_answer(ask, Rank::Metric(metric), (mine, "top_queries"), local, by)
    }

    /// As [`Self::cluster_top`] for the searches running now.
    ///
    /// # Errors
    ///
    /// As [`Self::cluster_top`].
    pub(super) fn cluster_live(
        &self,
        ask: &InsightsRequest,
        local: bool,
        by: Option<GroupBy>,
    ) -> Result<Vec<u8>, RestError> {
        let mine = self.live_body(ask);
        let own: Value = serde_json::from_slice(&mine).unwrap_or(Value::Null);
        let count = |key: &str| own.get(key).cloned().unwrap_or(Value::Null);
        let (untracked, disconnected) = (
            count("x_serverless_untracked"),
            count("x_serverless_disconnected"),
        );
        let out = self.cluster_answer(ask, Rank::Running, (mine, "live_queries"), local, by)?;
        // Only this node's count: a peer's is in its own local answer.
        let mut whole: Value = serde_json::from_slice(&out)
            .map_err(|_| RestError::illegal_argument("the answer is unreadable"))?;
        if let Some(map) = whole.as_object_mut() {
            map.insert("x_serverless_untracked".to_owned(), untracked);
            map.insert("x_serverless_disconnected".to_owned(), disconnected);
        }
        Ok(serde_json::to_vec(&whole).unwrap_or_default())
    }

    fn cluster_answer(
        &self,
        ask: &InsightsRequest,
        rank: Rank,
        (mine, key): (Vec<u8>, &'static str),
        local: bool,
        by: Option<GroupBy>,
    ) -> Result<Vec<u8>, RestError> {
        let size = usize::try_from(ask.size).unwrap_or(1_000);
        let own = records(&mine, key)
            .ok_or_else(|| RestError::illegal_argument("the node's own records are unreadable"))?;
        let peers = self
            .insight_peers
            .get()
            .filter(|_| !local && self.node_bool(&set::CLUSTER_ENABLED));
        let Some(peers) = peers else {
            return Ok(render(own, None, rank, size, by, key));
        };
        let per_node = millis(self.node_int(&set::PEER_TIMEOUT_MILLIS));
        let overall = millis(self.node_int(&set::TIMEOUT_MILLIS));
        // At most two cluster-wide answers at once on a node: each is a call
        // to every other node.
        let _slot = ClusterSlot::take(&self.insight_gathers)?;
        let got = gather(peers.as_ref(), &self.node_id, ask, rank, per_node, overall);
        let successful = got.answered.saturating_add(1);
        // A peer of an earlier build ignores the trace filter: keep only the
        // records of the trace asked for, whatever the peer sent.
        let answers = vec![only_trace(got.merged, &ask.trace_id), own];
        let failures: Vec<Value> = got
            .failures
            .iter()
            .map(|(id, reason)| json!({"node_id": id, "reason": reason}))
            .collect();
        let nodes = json!({
            "total": got.asked.saturating_add(1),
            "successful": successful,
            "failed": failures.len(),
            "failures": failures,
        });
        Ok(render(
            merge(answers, rank, size),
            Some(nodes),
            rank,
            size,
            by,
            key,
        ))
    }
}

/// The most cluster-wide answers a node makes at once.
const MAX_GATHERS: usize = 2;

/// A place among the cluster-wide answers a node is making, given back when
/// dropped.
struct ClusterSlot<'a>(&'a AtomicUsize);

impl<'a> ClusterSlot<'a> {
    fn take(held: &'a AtomicUsize) -> Result<Self, RestError> {
        if held.fetch_add(1, Ordering::AcqRel) >= MAX_GATHERS {
            held.fetch_sub(1, Ordering::AcqRel);
            return Err(RestError::exception(
                429,
                oss_rest::Exception::new(
                    "es_rejected_execution_exception",
                    "a cluster-wide top queries answer is being made already; retry or add local=true",
                ),
            ));
        }
        Ok(Self(held))
    }
}

impl Drop for ClusterSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl<S: BlobStore + 'static> LocalInsights for SearchService<S> {
    fn answer(&self, request: &InsightsRequest) -> (u16, String) {
        let body = if request.metric == "live" {
            self.live_body(request)
        } else if let Some(metric) = Metric::parse(&request.metric) {
            self.local_body(request, metric)
        } else {
            return (400, String::new());
        };
        (200, String::from_utf8_lossy(&body).into_owned()) // ALLOC: one answer.
    }
}

fn millis(n: i32) -> Duration {
    Duration::from_millis(u64::try_from(n).unwrap_or(0))
}

fn records(body: &[u8], key: &str) -> Option<Vec<Value>> {
    match serde_json::from_slice::<Value>(body)
        .ok()?
        .get_mut(key)?
        .take()
    {
        Value::Array(records) => Some(records),
        _ => None,
    }
}

fn render(
    found: Vec<Value>,
    nodes: Option<Value>,
    rank: Rank,
    size: usize,
    by: Option<GroupBy>,
    key: &str,
) -> Vec<u8> {
    let mut out = serde_json::Map::new();
    if let Some(nodes) = nodes {
        out.insert("_nodes".to_owned(), nodes);
    }
    match by {
        Some(by) => out.insert(
            "groups".to_owned(),
            Value::Array(group(found, by, rank, size)),
        ),
        None => out.insert(key.to_owned(), Value::Array(found)),
    };
    serde_json::to_vec(&Value::Object(out)).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    // docs/specs/query-insights-cluster AC-8
    #[test]
    fn a_third_cluster_wide_answer_is_refused_and_a_finished_one_gives_its_place_back() {
        let held = AtomicUsize::new(0);
        let first = ClusterSlot::take(&held).expect("one");
        let second = ClusterSlot::take(&held).expect("two");
        assert_eq!(
            ClusterSlot::take(&held).err().map(|e| e.status()),
            Some(429)
        );
        assert_eq!(held.load(Ordering::Relaxed), 2, "a refusal holds no place");
        drop(first);
        let third = ClusterSlot::take(&held).expect("a place is free");
        drop((second, third));
        assert_eq!(held.load(Ordering::Relaxed), 0);
    }
}
