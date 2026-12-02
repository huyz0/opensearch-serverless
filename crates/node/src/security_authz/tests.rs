use super::*;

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
        .find(|(methods, p, _)| *p == pattern && methods.contains(&method))
        .map(|(_, _, r)| *r)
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
fn an_outage_is_not_audited_as_a_privilege_decision() {
    use crate::security_setting::Category;
    assert_eq!(decision_category(None), Some(Category::GrantedPrivileges));
    assert_eq!(
        decision_category(Some(403)),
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
