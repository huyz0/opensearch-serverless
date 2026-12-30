//! What this node counted: predict requests and their latencies for each model, shown by
//! `profile` and `stats`. Everything is node memory, bounded, with no object-store request
//! of its own; reading a model's state is one document read, a count is one marker read.

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use oss_format::DocKind;
use oss_rest::{JSON, Request, Response, RestError};
use serde_json::{Map, Value, json};

use super::{MlService, bad};

/// The models whose counters are kept; one past it drops the least recently predicted.
const MAX_MODELS: usize = 256;
/// The latest latencies kept for a model's percentiles.
const WINDOW: usize = 1024;

/// One model's counters and its latest latencies, in microseconds.
#[derive(Default)]
struct Series {
    requests: u64,
    inferences: u64,
    request_micros: VecDeque<u64>,
    inference_micros: VecDeque<u64>,
    /// A counter of when it was last used, to drop the oldest.
    used: u64,
}

fn keep(window: &mut VecDeque<u64>, micros: u64) {
    if window.len() >= WINDOW {
        window.pop_front();
    }
    // ALLOC: at most WINDOW values a model, MAX_MODELS models.
    window.push_back(micros);
}

/// The node's predict counters.
#[derive(Default)]
pub(super) struct Stats {
    models: Mutex<(u64, HashMap<String, Series>)>,
}

impl Stats {
    /// Records one predict request of `id` that took `took`; `ok` says it answered.
    pub(super) fn record(&self, id: &str, took: Duration, ok: bool) {
        let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
        let mut guard = self.models.lock().unwrap_or_else(PoisonError::into_inner);
        let (clock, models) = &mut *guard;
        *clock = clock.saturating_add(1);
        if !models.contains_key(id) && models.len() >= MAX_MODELS {
            let oldest = models
                .iter()
                .min_by_key(|(_, s)| s.used)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                models.remove(&k);
            }
        }
        // ALLOC: one entry a model, at most MAX_MODELS.
        let series = models.entry(id.to_owned()).or_default();
        series.used = *clock;
        series.requests = series.requests.saturating_add(1);
        keep(&mut series.request_micros, micros);
        if ok {
            series.inferences = series.inferences.saturating_add(1);
            keep(&mut series.inference_micros, micros);
        }
    }

    /// The models with counters.
    fn ids(&self) -> Vec<String> {
        let guard = self.models.lock().unwrap_or_else(PoisonError::into_inner);
        guard.1.keys().cloned().collect()
    }

    /// `(requests, failures)` over every model.
    fn totals(&self) -> (u64, u64) {
        let guard = self.models.lock().unwrap_or_else(PoisonError::into_inner);
        guard.1.values().fold((0, 0), |(r, f), s| {
            (
                r.saturating_add(s.requests),
                f.saturating_add(s.requests.saturating_sub(s.inferences)),
            )
        })
    }

    /// A model's request and inference summaries.
    fn of(&self, id: &str) -> Option<(Value, Value)> {
        let guard = self.models.lock().unwrap_or_else(PoisonError::into_inner);
        let s = guard.1.get(id)?;
        Some((
            summary(s.requests, &s.request_micros),
            summary(s.inferences, &s.inference_micros),
        ))
    }
}

/// `count` and the latest latencies' extremes, mean and percentiles, in milliseconds.
fn summary(count: u64, micros: &VecDeque<u64>) -> Value {
    let mut sorted: Vec<u64> = micros.iter().copied().collect();
    sorted.sort_unstable();
    let ms = |m: u64| m as f64 / 1000.0;
    let at = |q: usize| {
        let last = sorted.len().saturating_sub(1);
        let i = last.saturating_mul(q) / 100;
        sorted.get(i).copied().map_or(0.0, ms)
    };
    let total: u64 = sorted.iter().fold(0, |a, m| a.saturating_add(*m));
    let n = u64::try_from(sorted.len()).unwrap_or(1).max(1);
    json!({
        "count": count,
        "max": sorted.last().copied().map_or(0.0, ms),
        "min": sorted.first().copied().map_or(0.0, ms),
        "average": ms(total.checked_div(n).unwrap_or(0)),
        "p50": at(50), "p90": at(90), "p99": at(99),
    })
}

impl MlService {
    /// One model's entry of a node profile; none when the model is gone.
    fn profile_of(&self, id: &str, req: &mut Request<'_>) -> Result<Option<Value>, RestError> {
        let mut marker = self.marker(req)?;
        let mut doc = Self::doc_buffer(req)?;
        let Some(model) = self.stored_in(DocKind::MlModels, id, &mut marker, &mut doc)? else {
            return Ok(None);
        };
        let state = model
            .get("model_state")
            .and_then(Value::as_str)
            .unwrap_or_default();
        let mut out = Map::new();
        out.insert("model_state".into(), json!(state));
        out.insert("predictor".into(), json!("native"));
        out.insert("target_worker_nodes".into(), json!([self.node_id]));
        out.insert("worker_nodes".into(), json!([self.node_id]));
        if let Some((requests, inferences)) = self.stats.of(id) {
            out.insert("model_inference_stats".into(), inferences);
            out.insert("predict_request_stats".into(), requests);
        }
        Ok(Some(Value::Object(out)))
    }

    fn node_body(&self, key: &str, inner: Value) -> Value {
        json!({"nodes": {self.node_id.as_str(): {key: inner}}})
    }

    /// `GET /profile/models`: the models this node has counted.
    pub(crate) fn profile_models(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let mut models = Map::new();
        for id in self.stats.ids() {
            if let Some(p) = self.profile_of(&id, req)? {
                models.insert(id, p);
            }
        }
        let out = self.node_body("models", Value::Object(models));
        resp.send(200, JSON, out.to_string().as_bytes())
    }

    /// `GET /profile/models/{model_id}`.
    pub(crate) fn profile_model(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let id = Self::model_id(req)?;
        let mut models = Map::new();
        if let Some(p) = self.profile_of(&id, req)? {
            models.insert(id, p);
        }
        let out = self.node_body("models", Value::Object(models));
        resp.send(200, JSON, out.to_string().as_bytes())
    }

    /// `GET /profile/tasks`: the tasks running on this node.
    pub(crate) fn profile_tasks(
        &self,
        _req: &mut Request<'_>,
        resp: &mut Response<'_>,
    ) -> Result<(), RestError> {
        let out = self.node_body("tasks", Value::Object(self.tasks.running()));
        resp.send(200, JSON, out.to_string().as_bytes())
    }

    fn count_of(&self, kind: DocKind, req: &mut Request<'_>) -> Result<usize, RestError> {
        let mut marker = self.marker(req)?;
        self.set_of(kind)?
            .names(&mut marker)
            .map(|n| n.len())
            .map_err(|e| super::failed(&e))
    }

    /// `GET /stats` and `GET /stats/{stat}`: the cluster counts by name (this node's store
    /// is the cluster's), and without names also this node's request counters.
    pub(crate) fn ml_stats(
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
        let mut out = Map::new();
        match wanted {
            Some(names) => {
                for name in names {
                    let kind = match name.as_str() {
                        "ml_model_count" => DocKind::MlModels,
                        "ml_connector_count" => DocKind::MlConnectors,
                        _ => return Err(bad("Wrong ML cluster level stat")),
                    };
                    out.insert(name, json!(self.count_of(kind, req)?));
                }
            }
            None => {
                out.insert(
                    "ml_model_count".into(),
                    json!(self.count_of(DocKind::MlModels, req)?),
                );
                out.insert(
                    "ml_connector_count".into(),
                    json!(self.count_of(DocKind::MlConnectors, req)?),
                );
                let (requests, failures) = self.stats.totals();
                out.insert(
                    "nodes".into(),
                    json!({self.node_id.as_str(): {
                        "ml_request_count": requests, "ml_failure_count": failures,
                    }}),
                );
            }
        }
        resp.send(200, JSON, Value::Object(out).to_string().as_bytes())
    }
}

#[cfg(test)]
#[path = "stats_tests.rs"]
mod tests;
