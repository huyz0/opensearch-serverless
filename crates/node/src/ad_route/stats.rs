//! `GET /stats`, `/stats/{stat}`, `/{node}/stats` and `/{node}/stats/{stat}`:
//! the plugin's detector counts and this node's model and request counters.
//!
//! The detector count is one read of the detector set. The split into
//! high-cardinality and single-stream detectors needs every detector's body,
//! so it is read at most once a [`CLASS_TTL`] and kept, never once a request.

use std::sync::PoisonError;
use std::time::{Duration, Instant};

use oss_meta::DocSet;
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::{AdService, bad, failed};

/// How long a split of the detectors into the two kinds is reused.
const CLASS_TTL: Duration = Duration::from_secs(60);

/// The node key of the answer: this node has no cluster-wide id.
const NODE: &str = "local";

/// The stats of the cluster, with the value this node reports.
const CLUSTER_STATS: &[&str] = &[
    "hc_detector_count",
    "anomaly_detectors_index_status",
    "anomaly_detection_state_status",
    "detector_count",
    "forecast_config_index_status",
    "anomaly_detection_job_index_status",
    "models_checkpoint_index_status",
    "single_stream_detector_count",
    "anomaly_results_index_status",
];

/// The counters of one node. They are zero until the runner reports them.
const NODE_STATS: &[&str] = &[
    "ad_execute_request_count",
    "ad_model_corruption_count",
    "ad_canceled_batch_task_count",
    "ad_hc_execute_request_count",
    "ad_hc_execute_failure_count",
    "model_count",
    "ad_execute_failure_count",
    "ad_batch_task_failure_count",
    "ad_total_batch_task_execution_count",
    "ad_executing_batch_task_count",
];

impl AdService {
    /// The numbers of high-cardinality and single-stream detectors among
    /// `total`, from the cache or one read of every detector.
    fn kinds(
        &self,
        set: &DocSet,
        total: usize,
        marker: &mut [u8],
    ) -> Result<(u64, u64), RestError> {
        let mut cache = self.kinds.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((at, hc, single)) = *cache
            && at.elapsed() < CLASS_TTL
            && hc.saturating_add(single) == u64::try_from(total).unwrap_or(u64::MAX)
        {
            return Ok((hc, single));
        }
        // ALLOC: one detector body buffer, once a cache miss.
        let mut body = vec![0u8; oss_format::DocKind::AdDetectors.max_doc_bytes()];
        let (mut hc, mut single) = (0u64, 0u64);
        set.for_each(marker, &mut body, &mut |_, bytes| {
            let categories = serde_json::from_slice::<Value>(bytes)
                .ok()
                .and_then(|d| d["detector"]["category_field"].as_array().map(Vec::len))
                .unwrap_or(0);
            if categories > 0 {
                hc = hc.saturating_add(1);
            } else {
                single = single.saturating_add(1);
            }
        })
        .map_err(|e| failed(&e))?;
        *cache = Some((Instant::now(), hc, single));
        Ok((hc, single))
    }

    /// The answer, restricted to `wanted` when the request named stats.
    pub(crate) fn stats(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let wanted: Option<Vec<String>> = req.path_param("stat").map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .map(str::to_owned)
                .collect()
        });
        if let Some(names) = &wanted
            && let Some(unknown) = names
                .iter()
                .find(|n| !CLUSTER_STATS.contains(&n.as_str()) && !NODE_STATS.contains(&n.as_str()))
        {
            let path = req.raw_path().to_owned();
            return Err(bad(format!(
                "request [{path}] contains unrecognized stat: [{unknown}]"
            )));
        }
        let keep = |name: &str| wanted.as_ref().is_none_or(|w| w.iter().any(|n| n == name));
        let mut marker = self.marker(req)?;
        let set = self.set()?;
        let total = set.names(&mut marker).map_err(|e| failed(&e))?.len();
        let (hc, single) = if keep("hc_detector_count") || keep("single_stream_detector_count") {
            self.kinds(&set, total, &mut marker)?
        } else {
            (0, 0)
        };
        let status = |exists: bool| if exists { "green" } else { "non-existent" };
        let mut out = Map::new();
        for name in CLUSTER_STATS.iter().filter(|n| keep(n)) {
            let value = match *name {
                "hc_detector_count" => json!(hc),
                "single_stream_detector_count" => json!(single),
                "detector_count" => json!(total),
                "anomaly_detectors_index_status" => json!(status(total > 0)),
                _ => json!("non-existent"),
            };
            out.insert((*name).to_owned(), value);
        }
        let mut node = Map::new();
        for name in NODE_STATS.iter().filter(|n| keep(n)) {
            node.insert((*name).to_owned(), json!(0));
        }
        if keep("models") {
            node.insert("models".to_owned(), json!([]));
        }
        out.insert("nodes".to_owned(), json!({ NODE: node }));
        resp.send(200, JSON, Value::Object(out).to_string().as_bytes())
    }
}
