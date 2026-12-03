//! The index maintenance routes (`_refresh`, `_flush`, `_forcemerge`,
//! `_cache/clear`), an index's `_stats`, the node attribute and pending task
//! tables, and the actions stock's security plugin names for them.

use oss_rest::Method;

use super::{GET_POST, NODES_INFO, Rule};

pub(super) const RULES: &[(&[Method], &str, Rule)] = &[
    (
        GET_POST,
        "/{index}/_refresh",
        Rule::Index("indices:admin/refresh"),
    ),
    (
        GET_POST,
        "/{index}/_flush",
        Rule::Index("indices:admin/flush"),
    ),
    (
        &[Method::Post],
        "/{index}/_forcemerge",
        Rule::Index("indices:admin/forcemerge"),
    ),
    (
        &[Method::Post],
        "/{index}/_cache/clear",
        Rule::Index("indices:admin/cache/clear"),
    ),
    (
        &[Method::Get],
        "/{index}/_stats",
        Rule::Index("indices:monitor/stats"),
    ),
    (
        &[Method::Get],
        "/{index}/_stats/{metric}",
        Rule::Index("indices:monitor/stats"),
    ),
    (&[Method::Get], "/_cat/nodeattrs", NODES_INFO),
    (
        &[Method::Get],
        "/_cat/pending_tasks",
        Rule::Cluster("cluster:monitor/task"),
    ),
    (
        &[Method::Get],
        "/_cluster/pending_tasks",
        Rule::Cluster("cluster:monitor/task"),
    ),
];
