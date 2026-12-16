//! `GET /_cat/thread_pool[/{thread_pool_patterns}]` and `GET
//! /_cat/recovery[/{index}]`, in the columns of `RestThreadPoolAction` and
//! `RestCatRecoveryAction` (server/src/main/java/org/opensearch/rest/action/
//! cat/) at 3.10.0 (docs/specs/cat-thread-pool-recovery). Neither makes a
//! store request.
//!
//! A node runs no Java thread pools: the thread pool table lists stock's
//! pools for the answering node alone, as `_nodes/stats` answers, with zero
//! counts. No shard copy is ever recovered here, since any node reads any
//! shard from the store, so the recovery table has its columns and no rows.

use std::sync::Arc;

use oss_coordinator::cat::table::Table;
use oss_rest::{Method, Request, Response, RestError, RouteError, Router};

use crate::health_route::HealthSource;
use crate::route_util::{flag, send_table};

#[path = "cat_nodeattrs.rs"]
mod cat_nodeattrs;

/// What both routes take: the cat table's options and the hints stock reads.
const PARAMS: &[&str] = &[
    "format",
    "v",
    "h",
    "s",
    "help",
    "local",
    "bytes",
    "time",
    "active_only",
    "detailed",
    "master_timeout",
    "cluster_manager_timeout",
];

/// `_cat/thread_pool`'s columns.
const POOL_COLUMNS: [&str; 22] = [
    "node_name",
    "node_id",
    "ephemeral_node_id",
    "pid",
    "host",
    "ip",
    "port",
    "name",
    "type",
    "active",
    "pool_size",
    "queue",
    "queue_size",
    "rejected",
    "largest",
    "completed",
    "total_wait_time",
    "core",
    "max",
    "size",
    "keep_alive",
    "parallelism",
];

/// The columns drawn when `h` names none.
const POOL_DEFAULTS: &[&str] = &["node_name", "name", "active", "queue", "rejected"];

/// Stock's other names for the thread pool columns.
const POOL_ALIASES: &[(&str, &str)] = &[
    ("nn", "node_name"),
    ("id", "node_id"),
    ("eid", "ephemeral_node_id"),
    ("p", "pid"),
    ("h", "host"),
    ("i", "ip"),
    ("po", "port"),
    ("n", "name"),
    ("t", "type"),
    ("a", "active"),
    ("psz", "pool_size"),
    ("q", "queue"),
    ("qs", "queue_size"),
    ("r", "rejected"),
    ("l", "largest"),
    ("c", "completed"),
    ("twt", "total_wait_time"),
    ("cr", "core"),
    ("mx", "max"),
    ("sz", "size"),
    ("ka", "keep_alive"),
    ("pl", "parallelism"),
];

/// Stock's pools, by name and kind, as `ThreadPool.THREAD_POOL_TYPES` types
/// the ones every node registers.
const POOLS: &[(&str, &str)] = &[
    ("analyze", "fixed"),
    ("fetch_shard_started", "scaling"),
    ("fetch_shard_store", "scaling"),
    ("flush", "scaling"),
    ("force_merge", "fixed"),
    ("generic", "scaling"),
    ("get", "fixed"),
    ("index_searcher", "resizable"),
    ("listener", "fixed"),
    ("management", "scaling"),
    ("merge", "scaling"),
    ("refresh", "scaling"),
    ("remote_download", "scaling"),
    ("remote_purge", "scaling"),
    ("remote_recovery", "scaling"),
    ("remote_refresh_retry", "scaling"),
    ("remote_state_checksum", "fixed"),
    ("remote_state_read", "fixed"),
    ("search", "resizable"),
    ("search_throttled", "resizable"),
    ("snapshot", "scaling"),
    ("snapshot_deletion", "scaling"),
    ("stream_search", "resizable"),
    ("system_read", "fixed"),
    ("system_write", "fixed"),
    ("translog_recovery", "fixed"),
    ("translog_sync", "fixed"),
    ("translog_transfer", "scaling"),
    ("warmer", "scaling"),
    ("write", "fixed"),
];

/// `_cat/recovery`'s columns.
const RECOVERY_COLUMNS: [&str; 26] = [
    "index",
    "shard",
    "start_time",
    "start_time_millis",
    "stop_time",
    "stop_time_millis",
    "time",
    "type",
    "stage",
    "source_host",
    "source_node",
    "target_host",
    "target_node",
    "repository",
    "snapshot",
    "files",
    "files_recovered",
    "files_percent",
    "files_total",
    "bytes",
    "bytes_recovered",
    "bytes_percent",
    "bytes_total",
    "translog_ops",
    "translog_ops_recovered",
    "translog_ops_percent",
];

/// The recovery columns drawn when `h` names none.
const RECOVERY_DEFAULTS: &[&str] = &[
    "index",
    "shard",
    "time",
    "type",
    "stage",
    "source_host",
    "source_node",
    "target_host",
    "target_node",
    "repository",
    "snapshot",
    "files",
    "files_recovered",
    "files_percent",
    "files_total",
    "bytes",
    "bytes_recovered",
    "bytes_percent",
    "bytes_total",
    "translog_ops",
    "translog_ops_recovered",
    "translog_ops_percent",
];

/// Stock's other names for the recovery columns.
const RECOVERY_ALIASES: &[(&str, &str)] = &[
    ("i", "index"),
    ("idx", "index"),
    ("s", "shard"),
    ("sh", "shard"),
    ("start", "start_time"),
    ("start_millis", "start_time_millis"),
    ("stop", "stop_time"),
    ("stop_millis", "stop_time_millis"),
    ("t", "time"),
    ("ti", "time"),
    ("ty", "type"),
    ("st", "stage"),
    ("shost", "source_host"),
    ("snode", "source_node"),
    ("thost", "target_host"),
    ("tnode", "target_node"),
    ("rep", "repository"),
    ("snap", "snapshot"),
    ("f", "files"),
    ("fr", "files_recovered"),
    ("fp", "files_percent"),
    ("tf", "files_total"),
    ("b", "bytes"),
    ("br", "bytes_recovered"),
    ("bp", "bytes_percent"),
    ("tb", "bytes_total"),
    ("to", "translog_ops"),
    ("tor", "translog_ops_recovered"),
    ("top", "translog_ops_percent"),
];

/// What the tables are drawn from.
struct CatNode {
    source: Arc<dyn HealthSource>,
    local: String,
}

impl CatNode {
    fn thread_pool(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let patterns = req
            .path_param("thread_pool_patterns")
            .map(|p| p.into_owned());
        let lease = self
            .source
            .members()
            .and_then(|m| m.into_iter().find(|l| l.node_id == self.local));
        let name = lease
            .as_ref()
            .map_or(self.local.as_str(), |l| l.display_name());
        let (host, port) = lease
            .as_ref()
            .and_then(|l| l.address.rsplit_once(':'))
            .map_or(("", ""), |(h, p)| {
                (h.trim_start_matches('[').trim_end_matches(']'), p)
            });
        let ephemeral = lease.as_ref().map_or("", |l| l.ephemeral_id.as_str());
        let pid = std::process::id().to_string();
        let mut table = Table::new(POOL_COLUMNS)
            .with_defaults(POOL_DEFAULTS)
            .with_aliases(POOL_ALIASES);
        for (pool, kind) in POOLS
            .iter()
            .filter(|(pool, _)| patterns.as_deref().is_none_or(|p| matches_any(p, pool)))
        {
            let zero = || Some("0".to_owned());
            let unset = || Some("-1".to_owned());
            // ALLOC: twenty-two short cells a pool, a fixed set. A node runs
            // no such pool, so the counts are zero, the queue bound and wait
            // time stock's "not set" -1, and the sizes empty, as stock draws
            // a pool it has no info for.
            table.row_opt([
                Some(name.to_owned()),
                Some(self.local.clone()),
                Some(ephemeral.to_owned()),
                Some(pid.clone()),
                Some(host.to_owned()),
                Some(host.to_owned()),
                Some(port.to_owned()),
                Some((*pool).to_owned()),
                Some((*kind).to_owned()),
                zero(),
                zero(),
                zero(),
                unset(),
                zero(),
                zero(),
                zero(),
                unset(),
                None,
                None,
                None,
                None,
                None,
            ]);
        }
        table
            .shape(req.param("h").as_deref(), req.param("s").as_deref())
            .map_err(RestError::illegal_argument)?;
        send_table(resp, &table.answer(format.as_deref(), verbose, None))
    }

    fn recovery(req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        let format = req.param("format");
        let verbose = flag(req, "v", false);
        let mut table = Table::new(RECOVERY_COLUMNS)
            .with_defaults(RECOVERY_DEFAULTS)
            .with_aliases(RECOVERY_ALIASES);
        table
            .shape(req.param("h").as_deref(), req.param("s").as_deref())
            .map_err(RestError::illegal_argument)?;
        send_table(resp, &table.answer(format.as_deref(), verbose, None))
    }
}

/// Whether `name` matches one of the comma-separated `patterns`, each a name
/// or a simple wildcard (`*`, `pre*`, `*post`, `pre*post`).
fn matches_any(patterns: &str, name: &str) -> bool {
    patterns.split(',').any(|p| match p.split_once('*') {
        None => p == name,
        Some((pre, post)) => {
            name.len() >= pre.len().saturating_add(post.len())
                && name.starts_with(pre)
                && name.ends_with(post)
        }
    })
}

/// Registers `GET /_cat/thread_pool[/{thread_pool_patterns}]`, `GET
/// /_cat/recovery[/{index}]` and the `cat_nodeattrs` routes, answering as node `local` over `source`'s
/// leases.
///
/// # Errors
///
/// A route registered twice.
pub fn routes(
    router: Router,
    source: Arc<dyn HealthSource>,
    local: &str,
) -> Result<Router, RouteError> {
    let service = Arc::new(CatNode {
        source,
        local: local.to_owned(),
    });
    let mut router = router;
    for path in [
        "/_cat/thread_pool",
        "/_cat/thread_pool/{thread_pool_patterns}",
    ] {
        let service = Arc::clone(&service);
        router = router.route(
            Method::Get,
            path,
            PARAMS,
            move |req: &mut Request<'_>, resp: &mut Response<'_>| service.thread_pool(req, resp),
        )?;
    }
    for path in ["/_cat/recovery", "/_cat/recovery/{index}"] {
        router = router.route(Method::Get, path, PARAMS, CatNode::recovery)?;
    }
    cat_nodeattrs::routes(router, Arc::clone(&service.source), local)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pattern_is_a_name_or_a_simple_wildcard() {
        assert!(matches_any("search", "search"));
        assert!(matches_any("get,search", "search"));
        assert!(matches_any("*", "write"));
        assert!(matches_any("wri*", "write"));
        assert!(matches_any("*ite", "write"));
        assert!(matches_any("s*h", "search"));
        assert!(!matches_any("s*h", "sh_long"));
        assert!(!matches_any("search", "search_throttled"));
        assert!(!matches_any("ab*ba", "aba"));
    }
}
