//! The index maintenance routes (`_refresh`, `_flush`, `_forcemerge`,
//! `_cache/clear`), an index's `_stats`, `_recovery`, `_shard_stores` and
//! `_segments`, the
//! node attribute, pending task and field data tables, and the actions
//! stock's security plugin names for them, and the SQL plugin's settings.

use oss_rest::Method;

use super::{GET_POST, NODES_INFO, NODES_STATS, Rule};

const SNAPSHOT_STATUS: Rule = Rule::Cluster("cluster:admin/snapshot/status");

pub(super) const RULES: &[(&[Method], &str, Rule)] = &[
    (
        &[Method::Get],
        "/_ingest/processor/grok",
        Rule::Cluster("cluster:admin/ingest/processor/grok/get"),
    ),
    (
        &[Method::Get],
        "/_script_language",
        Rule::Cluster("cluster:admin/script_language/get"),
    ),
    (
        &[Method::Get],
        "/_script_context",
        Rule::Cluster("cluster:admin/script_context/get"),
    ),
    (&[Method::Get], "/_tasks/{task_id}", Rule::AllAccess),
    (
        &[Method::Delete],
        "/_tasks/{task_id}",
        Rule::Cluster("cluster:admin/tasks/delete"),
    ),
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
        "/_dangling",
        Rule::Cluster("cluster:admin/indices/dangling/list"),
    ),
    (
        &[Method::Get],
        "/_cat/pending_tasks",
        Rule::Cluster("cluster:monitor/task"),
    ),
    (
        &[Method::Get],
        "/_remote/info",
        Rule::Cluster("cluster:monitor/remote/info"),
    ),
    (
        &[Method::Post],
        "/_snapshot/{repo}/_cleanup",
        Rule::Cluster("cluster:admin/repository/_cleanup"),
    ),
    (&[Method::Get], "/_snapshot/_status", SNAPSHOT_STATUS),
    (
        &[Method::Get],
        "/_snapshot/{repository}/_status",
        SNAPSHOT_STATUS,
    ),
    (
        &[Method::Get],
        "/_snapshot/{repository}/{snapshot}/_status",
        SNAPSHOT_STATUS,
    ),
    (
        &[Method::Get],
        "/_snapshot/{repository}/{snapshot}/{index}/_status",
        SNAPSHOT_STATUS,
    ),
    (
        &[Method::Post],
        "/_tasks/_cancel",
        Rule::Cluster("cluster:admin/tasks/cancel"),
    ),
    (
        &[Method::Get],
        "/_cluster/pending_tasks",
        Rule::Cluster("cluster:monitor/task"),
    ),
    (
        &[Method::Get],
        "/{index}/_recovery",
        Rule::Index("indices:monitor/recovery"),
    ),
    (
        &[Method::Get],
        "/{index}/_shard_stores",
        Rule::Index("indices:monitor/shard_stores"),
    ),
    (&[Method::Get], "/_cat/fielddata", NODES_STATS),
    (&[Method::Get], "/_cat/fielddata/{fields}", NODES_STATS),
    (
        &[Method::Get],
        "/{index}/_segments",
        Rule::Index("indices:monitor/segments"),
    ),
    (&[Method::Delete], "/", Rule::AllAccess),
    (
        &[Method::Get],
        "/_plugins/_sql/stats",
        Rule::Cluster("cluster:monitor/state"),
    ),
    (
        &[Method::Get],
        "/_opendistro/_sql/stats",
        Rule::Cluster("cluster:monitor/state"),
    ),
    (
        &[Method::Get],
        "/_plugins/_query/settings",
        Rule::Cluster("cluster:monitor/state"),
    ),
    (
        &[Method::Put],
        "/_plugins/_query/settings",
        Rule::Cluster("cluster:admin/settings/update"),
    ),
];
