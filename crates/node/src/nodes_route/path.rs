//! Node selectors and recognized metrics on the nodes-info path.

use oss_rest::RestError;

use crate::route_util::refuse;

/// The nodes APIs stock serves under the same paths that this does not:
/// read as a node name they would answer an empty list, so they are refused.
const NOT_SERVED: &[&str] = &["usage", "hot_threads", "reload_secure_settings"];

/// The metrics stock's nodes info takes.
const METRICS: &[&str] = &[
    "settings",
    "os",
    "process",
    "jvm",
    "thread_pool",
    "transport",
    "http",
    "plugins",
    "ingest",
    "aggregations",
    "indices",
    "search_pipelines",
];

/// Names from a request's path: node ids or metrics, none when not given.
pub(super) type Names = Option<Vec<String>>;

/// The node filter and the metrics of a request: one path segment is
/// metrics when every name in it is one, else node ids, as stock reads it.
pub(super) fn split(
    path: &str,
    first: Option<&str>,
    second: Option<&str>,
) -> Result<(Names, Names), RestError> {
    if let Some(api) = [first, second]
        .into_iter()
        .flatten()
        .find(|p| NOT_SERVED.contains(p))
    {
        // ALLOC: error path; one message.
        return Err(refuse(
            501,
            "unsupported_nodes_api",
            format!(
                "[_nodes/{api}] is not served: each node's measures are at its own \
                 GET /_prometheus/metrics, scraped where it runs, so no request fans out \
                 to every node"
            ),
        ));
    }
    // ALLOC: the names in the request's path.
    let names = |s: &str| s.split(',').map(str::to_owned).collect::<Vec<_>>();
    let (nodes, metrics) = match (first, second) {
        (None, _) => (None, None),
        (Some(one), None) if one.split(',').all(|m| METRICS.contains(&m) || m == "_all") => {
            (None, Some(names(one)))
        }
        (Some(one), None) => (Some(names(one)), None),
        (Some(one), Some(two)) => (Some(names(one)), Some(names(two))),
    };
    let metrics = metrics.filter(|ms| !ms.iter().any(|m| m == "_all"));
    if let Some(bad) = metrics
        .iter()
        .flatten()
        .find(|m| !METRICS.contains(&m.as_str()))
    {
        // ALLOC: error path; one message.
        return Err(refuse(
            400,
            "illegal_argument_exception",
            format!("request [{path}] contains unrecognized metric: [{bad}]"),
        ));
    }
    Ok((nodes, metrics))
}

/// `_cat/cluster_manager`'s columns (`RestClusterManagerAction`).
pub(super) const MANAGER_COLUMNS: [&str; 4] = ["id", "host", "ip", "node"];

/// Stock's other names for the cluster manager columns.
pub(super) const MANAGER_ALIASES: &[(&str, &str)] = &[("h", "host"), ("n", "node")];
