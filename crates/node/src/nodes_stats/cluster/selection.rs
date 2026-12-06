//! Selects the response sections of a cluster statistics request.

use std::collections::BTreeSet;

use oss_rest::{RestError, unrecognized_names};

const METRICS: &[&str] = &[
    "os",
    "jvm",
    "fs",
    "process",
    "ingest",
    "plugins",
    "network_types",
    "discovery_types",
    "packaging_types",
    "indices",
];

const INDEX_METRICS: &[&str] = &[
    "shards",
    "docs",
    "store",
    "fielddata",
    "query_cache",
    "completion",
    "segments",
    "analysis",
    "mappings",
];

pub(super) struct Selection<'a> {
    metrics: BTreeSet<&'a str>,
    indices: BTreeSet<&'a str>,
}

impl<'a> Selection<'a> {
    pub(super) fn parse(
        path: &str,
        metrics: Option<&'a str>,
        indices: Option<&'a str>,
    ) -> Result<Self, RestError> {
        let metrics = metrics.unwrap_or("_all");
        let named = names(metrics);
        let wants_indices = named.contains("indices") || named.contains("_all");
        let indices = indices.unwrap_or(if wants_indices { "_all" } else { "" });
        let index_names = names(indices);
        if named.len() > 1 && named.contains("_all") {
            // ALLOC: one diagnostic with the bounded path and metric value.
            return Err(RestError::illegal_argument(format!(
                "request [{path}] contains _all and individual metrics [{metrics}]"
            )));
        }
        if index_names.len() > 1 && index_names.contains("_all") {
            // ALLOC: one diagnostic with the bounded path and metric value.
            return Err(RestError::illegal_argument(format!(
                "request [{path}] contains _all and individual index metrics [{indices}]"
            )));
        }
        if !wants_indices && !index_names.is_empty() {
            // ALLOC: one diagnostic with the bounded path and metric value.
            return Err(RestError::illegal_argument(format!(
                "request [{path}] contains index metrics [{indices}] but indices stats not requested"
            )));
        }
        validate(path, "metric", &named, METRICS)?;
        validate(path, "index metric", &index_names, INDEX_METRICS)?;
        Ok(Self {
            metrics: named,
            indices: index_names,
        })
    }

    pub(super) fn has(&self, metric: &str) -> bool {
        self.metrics.contains("_all") || self.metrics.contains(metric)
    }

    pub(super) fn has_index(&self, metric: &str) -> bool {
        self.indices.contains("_all") || self.indices.contains(metric)
    }

    pub(super) fn has_nodes(&self) -> bool {
        METRICS
            .iter()
            .any(|metric| *metric != "indices" && self.has(metric))
    }
}

fn names(value: &str) -> BTreeSet<&str> {
    // ALLOC: at most one borrowed name per bounded request selector.
    value
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

fn validate(
    path: &str,
    kind: &str,
    names: &BTreeSet<&str>,
    allowed: &[&str],
) -> Result<(), RestError> {
    if names.contains("_all") {
        return Ok(());
    }
    // ALLOC: at most one borrowed name per bounded request selector.
    let invalid: BTreeSet<_> = names
        .iter()
        .copied()
        .filter(|name| !allowed.contains(name))
        .collect();
    if invalid.is_empty() {
        return Ok(());
    }
    Err(unrecognized_names(
        path,
        kind,
        &invalid,
        allowed.iter().copied(),
    ))
}
