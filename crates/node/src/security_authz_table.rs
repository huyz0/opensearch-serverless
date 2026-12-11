//! The authorization rules by pattern, built once from the tables in
//! [`super`], so a request finds its rule by a hash of its pattern and not
//! by a scan of every row.

use oss_rest::Method;

use super::{
    ALL_ACCESS, GET, HANDLER, NODES_INFO, NODES_STATS, RULES, Rule, doc_reads, ids, knn,
    maintenance, notifications,
};

const CLUSTER_STATS: Rule = Rule::Cluster("cluster:monitor/stats");

/// Node discovery and statistics are separate cluster permissions.
const DISCOVERY: &[(&[Method], &str, Rule)] = &[
    (GET, "/_nodes", NODES_INFO),
    (GET, "/_nodes/{node_id}", NODES_INFO),
    (GET, "/_nodes/{node_id}/{metric}", NODES_INFO),
    (GET, "/_nodes/{node_id}/info/{metric}", NODES_INFO),
    (GET, "/_nodes/stats/info/{metric}", NODES_INFO),
    (GET, "/_trace/{trace_id}", NODES_STATS),
    (GET, "/_nodes/stats", NODES_STATS),
    (GET, "/_nodes/stats/{metric}", NODES_STATS),
    (GET, "/_nodes/stats/stats/{metric}", NODES_STATS),
    (GET, "/_nodes/stats/{metric}/{index_metric}", NODES_STATS),
    (
        GET,
        "/_nodes/{node_id}/stats/{metric}/{index_metric}",
        NODES_STATS,
    ),
    (GET, "/_nodes/{node_id}/stats", NODES_STATS),
    (GET, "/_nodes/{node_id}/stats/{metric}", NODES_STATS),
    (GET, "/_cluster/stats", CLUSTER_STATS),
    (GET, "/_cluster/stats/nodes/{node_id}", CLUSTER_STATS),
    (
        GET,
        "/_cluster/stats/{metric}/nodes/{node_id}",
        CLUSTER_STATS,
    ),
    (
        GET,
        "/_cluster/stats/{metric}/{index_metric}/nodes/{node_id}",
        CLUSTER_STATS,
    ),
    (GET, "/_cat/nodes", NODES_INFO),
    (GET, "/_cat/plugins", NODES_INFO),
    (GET, "/_cat/thread_pool", NODES_INFO),
    (GET, "/_cat/thread_pool/{thread_pool_patterns}", NODES_INFO),
];

/// What a pattern resolves to; built once, so a request finds its rule by a
/// hash of its pattern and not by a scan of every row.
pub(super) enum Entry {
    Handler,
    AllAccess,
    /// The rows for the pattern, in table order: the first whose methods
    /// hold the request's method wins.
    Rows(Vec<(&'static [Method], Rule)>),
}

pub(super) fn table() -> &'static std::collections::HashMap<&'static str, Entry> {
    static TABLE: std::sync::OnceLock<std::collections::HashMap<&'static str, Entry>> =
        std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        // ALLOC: once per process, one entry a pattern of the tables.
        let mut map = std::collections::HashMap::new();
        for (methods, pattern, rule) in RULES
            .iter()
            .chain(DISCOVERY.iter())
            .chain(doc_reads::RULES.iter())
            .chain(ids::RULES.iter())
            .chain(knn::RULES.iter())
            .chain(maintenance::RULES.iter())
            .chain(notifications::RULES.iter())
            .chain(super::handler::SSL.iter())
        {
            if let Entry::Rows(rows) = map
                .entry(*pattern)
                .or_insert_with(|| Entry::Rows(Vec::new()))
            {
                // ALLOC: as above.
                rows.push((*methods, *rule));
            }
        }
        // The handler and all-access lists decide before any row.
        for pattern in HANDLER {
            map.insert(*pattern, Entry::Handler);
        }
        for pattern in ALL_ACCESS {
            map.entry(*pattern)
                .and_modify(|e| {
                    if !matches!(e, Entry::Handler) {
                        *e = Entry::AllAccess;
                    }
                })
                .or_insert(Entry::AllAccess);
        }
        map
    })
}
