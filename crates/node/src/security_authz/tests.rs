use super::*;

#[test]
fn grok_discovery_requires_the_stock_cluster_action() {
    let path = "/_ingest/processor/grok";
    assert_eq!(
        rule(Some(Method::Get), path),
        Some(Rule::Cluster("cluster:admin/ingest/processor/grok/get"))
    );
    assert_eq!(rule(Some(Method::Post), path), None);
}

#[test]
fn clearing_knn_cache_requires_its_index_action_for_post_and_get() {
    let pattern = "/_plugins/_knn/clear_cache/{index}";
    for method in [Method::Post, Method::Get] {
        assert_eq!(
            rule(Some(method), pattern),
            Some(Rule::Index("indices:admin/knn_clear_cache_action"))
        );
    }
    assert_eq!(rule(Some(Method::Put), pattern), None);
}

/// The scan the table replaced: the oracle of the table test.
fn rule_scan(method: Option<Method>, pattern: &str) -> Option<Rule> {
    let Some(method) = method else {
        return Some(Rule::AllAccess);
    };
    if HANDLER.contains(&pattern) {
        return Some(Rule::Handler);
    }
    if ALL_ACCESS.contains(&pattern) {
        return Some(Rule::AllAccess);
    }
    RULES
        .iter()
        .chain(knn::RULES.iter())
        .chain(maintenance::RULES.iter())
        .find(|(methods, p, _)| *p == pattern && methods.contains(&method))
        .map(|(_, _, r)| *r)
}

// docs/specs/query-insights AC-8
#[test]
fn an_insights_route_is_all_access() {
    assert_eq!(
        rule_of(false, Some(Method::Get), "/_insights/top_queries"),
        Rule::AllAccess
    );
    assert!(ALL_ACCESS.contains(&"/_insights/top_queries"));
}

// docs/specs/security-authz AC-6
#[test]
fn a_route_with_no_row_and_a_prefix_route_need_all_access() {
    assert_eq!(rule(Some(Method::Get), "/new/{index}/route"), None);
    assert_eq!(
        rule_of(false, Some(Method::Get), "/new/{index}/route"),
        Rule::AllAccess
    );
    assert_eq!(rule_of(true, None, "/_plugins/_ml"), Rule::AllAccess);
    assert_eq!(
        rule_of(false, Some(Method::Get), "/{index}/_search"),
        Rule::Filtered("indices:data/read/search")
    );
    assert_eq!(
        rule_of(false, Some(Method::Delete), "/{index}/_search"),
        Rule::AllAccess,
        "a method with no row for a known pattern is not allowed through"
    );
}

// docs/specs/stock-snapshot-restore AC-7: registering a stock repository
// is a cluster-admin act, as every repository and snapshot route is.
// docs/specs/stock-discovery: the discovery routes are cluster monitor
// actions, as stock's are; multi get checks its body before reading documents.
#[test]
fn the_discovery_routes_are_cluster_monitor_actions_and_multi_get_checks_its_body() {
    assert_eq!(
        rule_of(false, Some(Method::Get), "/_cluster/settings/_describe"),
        Rule::Cluster("cluster:monitor/settings/describe")
    );
    for method in [Method::Get, Method::Head] {
        assert_eq!(
            rule_of(false, Some(method), "/"),
            Rule::Cluster("cluster:monitor/main")
        );
    }
    for pattern in [
        "/_nodes",
        "/_nodes/{node_id}",
        "/_nodes/{node_id}/{metric}",
        "/_nodes/{node_id}/info/{metric}",
        "/_nodes/stats/info/{metric}",
        "/_cat/nodes",
        "/_cat/plugins",
        "/_cat/thread_pool",
        "/_cat/thread_pool/{thread_pool_patterns}",
    ] {
        assert_eq!(rule_of(false, Some(Method::Get), pattern), NODES_INFO);
    }
    for pattern in ["/_cat/cluster_manager", "/_cat/master"] {
        assert_eq!(
            rule_of(false, Some(Method::Get), pattern),
            Rule::Cluster("cluster:monitor/state")
        );
    }
    for pattern in [
        "/_nodes/stats",
        "/_nodes/stats/{metric}",
        "/_nodes/stats/stats/{metric}",
        "/_nodes/stats/{metric}/{index_metric}",
        "/_nodes/{node_id}/stats/{metric}/{index_metric}",
        "/_nodes/{node_id}/stats",
        "/_nodes/{node_id}/stats/{metric}",
    ] {
        assert_eq!(rule_of(false, Some(Method::Get), pattern), NODES_STATS);
    }
    for pattern in [
        "/_cluster/stats",
        "/_cluster/stats/nodes/{node_id}",
        "/_cluster/stats/{metric}/nodes/{node_id}",
        "/_cluster/stats/{metric}/{index_metric}/nodes/{node_id}",
    ] {
        assert_eq!(
            rule_of(false, Some(Method::Get), pattern),
            Rule::Cluster("cluster:monitor/stats")
        );
    }
    for pattern in ["/_mget", "/{index}/_mget"] {
        assert_eq!(
            rule_of(false, Some(Method::Post), pattern),
            Rule::Body("indices:data/read/mget")
        );
    }
}

#[test]
fn either_named_index_settings_path_has_the_same_authorization() {
    for pattern in ["/{index}/_settings/{name}", "/{index}/_setting/{name}"] {
        assert_eq!(rule(Some(Method::Get), pattern), Some(Rule::AllAccess));
    }
}

#[test]
fn every_repository_and_snapshot_route_needs_all_access() {
    for method in [Method::Put, Method::Post, Method::Get, Method::Delete] {
        for pattern in [
            "/_snapshot/{repo}",
            "/_snapshot/{repo}/_verify",
            "/_snapshot/{repo}/{name}",
            "/_snapshot/{repo}/{name}/_restore",
        ] {
            assert_eq!(rule_of(false, Some(method), pattern), Rule::AllAccess);
        }
    }
}

#[test]
fn repository_cleanup_has_its_stock_action() {
    assert_eq!(
        rule(Some(Method::Post), "/_snapshot/{repo}/_cleanup"),
        Some(Rule::Cluster("cluster:admin/repository/_cleanup")),
    );
}

#[test]
fn an_outage_is_not_audited_as_a_privilege_decision() {
    use crate::security_setting::Category;
    assert_eq!(decision_category(None), Some(Category::GrantedPrivileges));
    assert_eq!(
        decision_category(Some(403)),
        Some(Category::MissingPrivileges)
    );
    assert_eq!(
        decision_category(Some(501)),
        Some(Category::MissingPrivileges)
    );
    assert_eq!(decision_category(Some(503)), None);
}

#[test]
fn the_rule_table_answers_like_the_full_scan() {
    let methods = [
        None,
        Some(Method::Get),
        Some(Method::Head),
        Some(Method::Post),
        Some(Method::Put),
        Some(Method::Delete),
    ];
    let patterns = RULES
        .iter()
        .chain(knn::RULES.iter())
        .chain(maintenance::RULES.iter())
        .map(|r| r.1)
        .chain(HANDLER.iter().copied())
        .chain(ALL_ACCESS.iter().copied())
        .chain(["/not/a/route", "", "/{index}/_search/extra"]);
    let mut checked = 0;
    for pattern in patterns {
        for m in methods {
            assert_eq!(rule(m, pattern), rule_scan(m, pattern), "{m:?} {pattern}");
            checked += 1;
        }
    }
    assert!(checked > 300, "{checked}");
}

// docs/specs/plugin-change-hint AC-9
#[test]
fn naming_a_plugin_topic_changed_needs_its_own_cluster_permission_and_only_by_post() {
    let pattern = "/_plugins/_serverless/plugins/{plugin}/topics/{topic}/_changed";
    assert_eq!(
        rule(Some(Method::Post), pattern),
        Some(Rule::Cluster("cluster:admin/plugins/topic_changed"))
    );
    assert_eq!(rule(Some(Method::Get), pattern), None);
}

// docs/specs/index-maintenance AC-5
#[test]
fn the_maintenance_calls_need_their_index_action_and_the_index_less_forms_all_access() {
    for (method, pattern, action) in [
        (Method::Post, "/{index}/_flush", "indices:admin/flush"),
        (Method::Get, "/{index}/_flush", "indices:admin/flush"),
        (
            Method::Post,
            "/{index}/_forcemerge",
            "indices:admin/forcemerge",
        ),
        (
            Method::Post,
            "/{index}/_cache/clear",
            "indices:admin/cache/clear",
        ),
    ] {
        assert_eq!(
            rule(Some(method), pattern),
            Some(Rule::Index(action)),
            "{pattern}"
        );
    }
    for (method, pattern) in [
        (Method::Post, "/_flush"),
        (Method::Get, "/_flush"),
        (Method::Post, "/_forcemerge"),
        (Method::Post, "/_cache/clear"),
    ] {
        assert_eq!(
            rule(Some(method), pattern),
            Some(Rule::AllAccess),
            "{pattern}"
        );
    }
}

// docs/specs/mtermvectors AC-6: a multi term vectors names its index in the
// path, its handler holds every item to it, and the index-less form needs
// all_access.
#[test]
fn a_multi_term_vectors_is_its_index_read_action() {
    for method in [Method::Get, Method::Post] {
        assert_eq!(
            rule_of(false, Some(method), "/{index}/_mtermvectors"),
            Rule::Filtered("indices:data/read/mtv")
        );
        assert_eq!(
            rule_of(false, Some(method), "/_mtermvectors"),
            Rule::AllAccess
        );
    }
}

// docs/specs/index-stats: an index's stats is its monitor action, and the
// index-less form needs all_access.
#[test]
fn index_stats_is_its_index_monitor_action() {
    for path in ["/{index}/_stats", "/{index}/_stats/{metric}"] {
        assert_eq!(
            rule_of(false, Some(Method::Get), path),
            Rule::Index("indices:monitor/stats"),
            "{path}"
        );
    }
    for path in ["/_stats", "/_stats/{metric}"] {
        assert_eq!(
            rule_of(false, Some(Method::Get), path),
            Rule::AllAccess,
            "{path}"
        );
    }
}

// docs/specs/cat-nodeattrs-pending: the node attributes table is the nodes
// info action, and the pending tasks are stock's cluster task action.
#[test]
fn nodeattrs_and_pending_tasks_are_cluster_monitor_actions() {
    assert_eq!(
        rule_of(false, Some(Method::Get), "/_cat/nodeattrs"),
        NODES_INFO
    );
    for path in ["/_cat/pending_tasks", "/_cluster/pending_tasks"] {
        assert_eq!(
            rule_of(false, Some(Method::Get), path),
            Rule::Cluster("cluster:monitor/task"),
            "{path}"
        );
    }
}

// docs/specs/recovery-shard-stores AC-4: an index's recovery and shard stores
// are its monitor actions, the index-less forms need all_access, and the field
// data table is the nodes stats action.
#[test]
fn recovery_shard_stores_and_fielddata_rules() {
    assert_eq!(
        rule_of(false, Some(Method::Get), "/{index}/_recovery"),
        Rule::Index("indices:monitor/recovery")
    );
    assert_eq!(
        rule_of(false, Some(Method::Get), "/{index}/_shard_stores"),
        Rule::Index("indices:monitor/shard_stores")
    );
    for path in ["/_recovery", "/_shard_stores"] {
        assert_eq!(
            rule_of(false, Some(Method::Get), path),
            Rule::AllAccess,
            "{path}"
        );
    }
    for path in ["/_cat/fielddata", "/_cat/fielddata/{fields}"] {
        assert_eq!(
            rule_of(false, Some(Method::Get), path),
            NODES_STATS,
            "{path}"
        );
    }
}

// docs/specs/index-segments: an index's segments is its monitor action, and
// the index-less form needs all_access.
#[test]
fn index_segments_is_its_index_monitor_action() {
    assert_eq!(
        rule_of(false, Some(Method::Get), "/{index}/_segments"),
        Rule::Index("indices:monitor/segments")
    );
    assert_eq!(
        rule_of(false, Some(Method::Get), "/_segments"),
        Rule::AllAccess
    );
}

#[test]
fn catalog_pages_require_all_access() {
    for path in [
        "/_mapping",
        "/_mappings",
        "/_mapping/field/{fields}",
        "/_mappings/field/{fields}",
        "/_settings",
        "/_settings/{name}",
        "/_cat/snapshots",
        "/_cat/snapshots/{repo}",
    ] {
        assert_eq!(
            rule(Some(Method::Get), path),
            Some(Rule::AllAccess),
            "{path}"
        );
    }
}

#[test]
fn access_state_requires_all_access() {
    for (method, path) in [
        (Method::Put, "/{index}/_block/{block}"),
        (Method::Post, "/{index}/_open"),
        (Method::Post, "/{index}/_close"),
    ] {
        assert_eq!(rule(Some(method), path), Some(Rule::AllAccess));
    }
}

#[test]
fn stream_ops_require_admin() {
    for (method, path) in [
        (Method::Post, "/_data_stream/_modify"),
        (Method::Get, "/_data_stream/_stats"),
        (Method::Get, "/_data_stream/{name}/_stats"),
    ] {
        assert_eq!(rule(Some(method), path), Some(Rule::AllAccess));
    }
}

#[test]
fn bounded_clone_and_rethrottle_require_admin() {
    for method in [Method::Put, Method::Post] {
        assert_eq!(
            rule(Some(method), "/{index}/_clone/{target}"),
            Some(Rule::AllAccess)
        );
    }
    assert_eq!(
        rule(
            Some(Method::Put),
            "/_snapshot/{repo}/{name}/_clone/{target}"
        ),
        Some(Rule::AllAccess)
    );
    for path in [
        "/_reindex/{task_id}/_rethrottle",
        "/_delete_by_query/{task_id}/_rethrottle",
        "/_update_by_query/{task_id}/_rethrottle",
    ] {
        assert_eq!(rule(Some(Method::Post), path), Some(Rule::AllAccess));
    }
}
