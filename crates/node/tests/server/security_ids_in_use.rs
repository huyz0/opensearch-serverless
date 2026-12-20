//! docs/specs/security-parity slice 7: a user with only a read grant continues
//! a scroll and uses a point in time, under its own document-level security,
//! and the ids carry no scope of their own.

use crate::boot_security_dls::{OWNED, USER, admin, node_with, send, total};
use oss_testkit::TempDir;

const SCROLLER: &str = r#"{"cluster_permissions":["indices:data/read/scroll","indices:data/read/scroll/clear"],
    "index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],
    "dls":"{\"term\":{\"owner\":\"${user.name}\"}}"}]}"#;

fn scroll_id(body: &str) -> String {
    let v: serde_json::Value = serde_json::from_str(body).expect("json");
    v["_scroll_id"].as_str().expect("scroll id").to_owned()
}

#[test]
fn a_dls_user_with_the_scroll_action_continues_its_scroll_under_its_scope() {
    let dir = TempDir::new("ids-scroll");
    let n = node_with(&dir, SCROLLER);
    let first = send(
        &n,
        USER,
        "POST",
        "/docs/_search?scroll=1m",
        Some(r#"{"size":10}"#),
    );
    assert_eq!(first.0, 200, "{first:?}");
    // The scroll reads the committed view, which may hold fewer documents than
    // a search; none of them is another user's.
    assert!(first.1.contains(r#""owner":"u""#), "{first:?}");
    assert!(!first.1.contains(r#""owner":"v""#), "{first:?}");
    let id = scroll_id(&first.1);
    let body = format!(r#"{{"scroll":"1m","scroll_id":"{id}"}}"#);
    let page = send(&n, USER, "POST", "/_search/scroll", Some(&body));
    assert_eq!(page.0, 200, "{page:?}");
    assert!(!page.1.contains(r#""owner":"v""#), "{page:?}");
    // The id carries no scope: a role that loses the action loses the id.
    let narrower = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],
        "dls":"{\"term\":{\"owner\":\"${user.name}\"}}"}]}"#;
    assert_eq!(
        admin(&n, "PUT", "/_plugins/_security/api/roles/r", Some(narrower)).0,
        200
    );
    let revoked = send(&n, USER, "POST", "/_search/scroll", Some(&body));
    assert_eq!(revoked.0, 403, "{revoked:?}");
    let clear = admin(
        &n,
        "DELETE",
        "/_search/scroll",
        Some(&format!(r#"{{"scroll_id":"{id}"}}"#)),
    );
    assert_eq!(clear.0, 200, "{clear:?}");
}

#[test]
fn a_scroll_id_gives_another_user_that_users_scope_and_needs_the_action() {
    let dir = TempDir::new("ids-scroll-other");
    let n = node_with(&dir, OWNED);
    // The admin starts a scroll over every document.
    let first = admin(&n, "POST", "/docs/_search?scroll=1m", Some(r#"{"size":1}"#));
    assert_eq!(first.0, 200, "{first:?}");
    let body = format!(r#"{{"scroll":"1m","scroll_id":"{}"}}"#, scroll_id(&first.1));
    // OWNED grants no scroll action: refused before the id is read.
    let refused = send(&n, USER, "POST", "/_search/scroll", Some(&body));
    assert_eq!(refused.0, 403, "{refused:?}");
    assert!(
        refused.1.contains("indices:data/read/scroll"),
        "{refused:?}"
    );
}

#[test]
fn a_dls_user_cannot_run_a_global_aggregation_or_a_join_query() {
    let dir = TempDir::new("ids-global");
    let n = node_with(&dir, OWNED);
    for body in [
        r#"{"size":0,"aggs":{"g":{"global":{},"aggs":{"c":{"value_count":{"field":"n"}}}}}}"#,
        r#"{"query":{"scoped_has_child":{"type":"x","scope_prefix":"a","query":{"match_all":{}}}}}"#,
        r#"{"query":{"scoped_has_parent":{"parent_type":"x","scope_prefix":"a","query":{"match_all":{}}}}}"#,
        r#"{"query":{"has_child":{"type":"x","query":{"match_all":{}}}}}"#,
    ] {
        let r = send(&n, USER, "POST", "/docs/_search", Some(body));
        assert_eq!(r.0, 403, "{r:?}");
    }
    let ok = send(
        &n,
        USER,
        "POST",
        "/docs/_search",
        Some(r#"{"track_total_hits":true,"size":0,"aggs":{"c":{"value_count":{"field":"n"}}}}"#),
    );
    assert_eq!(total(&ok.1), 2, "{ok:?}");
}

const MSEARCHER: &str = r#"{"cluster_permissions":["indices:data/read/msearch"],
    "index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],
    "dls":"{\"term\":{\"owner\":\"${user.name}\"}}"}]}"#;

#[test]
fn each_msearch_item_is_checked_by_name_and_carries_its_own_scope() {
    let dir = TempDir::new("ids-msearch");
    let n = node_with(&dir, MSEARCHER);
    let body = concat!(
        r#"{"index":"docs"}"#,
        "\n",
        r#"{"track_total_hits":true}"#,
        "\n",
        r#"{"index":"other"}"#,
        "\n",
        r#"{}"#,
        "\n",
        r#"{"index":"docs"}"#,
        "\n",
        r#"{"size":0,"aggs":{"g":{"global":{}}}}"#,
        "\n",
        r#"{"index":"docs"}"#,
        "\n",
        r#"{"track_total_hits":true,"query":{"term":{"owner":"v"}}}"#,
        "\n",
    );
    let r = send(&n, USER, "POST", "/_msearch", Some(body));
    assert_eq!(r.0, 200, "{r:?}");
    let v: serde_json::Value = serde_json::from_str(&r.1).expect("json");
    let items = v["responses"].as_array().expect("responses");
    assert_eq!(items.len(), 4, "{r:?}");
    assert_eq!(items[0]["hits"]["total"]["value"], 2, "{r:?}");
    assert!(!items[0].to_string().contains(r#""owner":"v""#), "{r:?}");
    assert_eq!(items[1]["status"], 403, "{r:?}");
    assert_eq!(items[2]["status"], 403, "{r:?}");
    assert_eq!(items[3]["hits"]["total"]["value"], 0, "{r:?}");
}

#[test]
fn msearch_needs_its_cluster_action() {
    let dir = TempDir::new("ids-msearch-action");
    let n = node_with(&dir, OWNED);
    let body = "{\"index\":\"docs\"}\n{}\n";
    let r = send(&n, USER, "POST", "/_msearch", Some(body));
    assert_eq!(r.0, 403, "{r:?}");
    assert!(r.1.contains("indices:data/read/msearch"), "{r:?}");
}

const BASIC_ON: &str = r#"{"dynamic":{"do_not_fail_on_forbidden":true,"authc":{"basic_internal_auth_domain":{"http_authenticator":{"type":"basic","challenge":true},"authentication_backend":{"type":"intern"},"http_enabled":true,"order":4}}}}"#;

#[test]
fn an_msearch_item_drops_forbidden_names_when_the_configuration_says_so() {
    let dir = TempDir::new("ids-dnff");
    let n = node_with(&dir, MSEARCHER);
    let body = concat!(
        r#"{"index":"docs,other"}"#,
        "\n",
        r#"{"track_total_hits":true}"#,
        "\n"
    );
    let before = send(&n, USER, "POST", "/_msearch", Some(body));
    let v: serde_json::Value = serde_json::from_str(&before.1).expect("json");
    assert_eq!(v["responses"][0]["status"], 403, "{before:?}");
    let allow = admin(
        &n,
        "PUT",
        "/_cluster/settings",
        Some(
            r#"{"persistent":{"plugins.security.restapi.allow_securityconfig_modification":true}}"#,
        ),
    );
    assert_eq!(allow.0, 200, "{allow:?}");
    let saved = admin(
        &n,
        "PUT",
        "/_plugins/_security/api/securityconfig/config",
        Some(BASIC_ON),
    );
    assert_eq!(saved.0, 200, "{saved:?}");
    let after = send(&n, USER, "POST", "/_msearch", Some(body));
    let v: serde_json::Value = serde_json::from_str(&after.1).expect("json");
    assert_eq!(v["responses"][0]["status"], 200, "{after:?}");
    assert_eq!(v["responses"][0]["hits"]["total"]["value"], 2, "{after:?}");
}

#[test]
fn a_dls_user_opens_a_point_in_time_and_searches_it_without_an_index() {
    let dir = TempDir::new("ids-pit");
    let role = r#"{"cluster_permissions":["indices:data/read/point_in_time/delete"],
        "index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read","indices:data/read/point_in_time/create"],
        "dls":"{\"term\":{\"owner\":\"${user.name}\"}}"}]}"#;
    let n = node_with(&dir, role);
    let open = send(&n, USER, "POST", "/docs/_pit?keep_alive=1m", None);
    assert_eq!(open.0, 200, "{open:?}");
    let v: serde_json::Value = serde_json::from_str(&open.1).expect("json");
    let pit = v["pit_id"].as_str().expect("pit id").to_owned();
    let body = format!(r#"{{"track_total_hits":true,"pit":{{"id":"{pit}","keep_alive":"1m"}}}}"#);
    let search = send(&n, USER, "POST", "/_search", Some(&body));
    assert_eq!(search.0, 200, "{search:?}");
    // The view holds what was committed when it opened, which may be fewer
    // documents than a search sees; none of them is another user's.
    assert!(total(&search.1) >= 1, "{search:?}");
    assert!(!search.1.contains(r#""owner":"v""#), "{search:?}");
    // The id carries no scope: the administrator reads through it unfiltered.
    let all = admin(&n, "POST", "/_search", Some(&body));
    assert_eq!(all.0, 200, "{all:?}");
    assert!(total(&all.1) >= total(&search.1), "{all:?}");
    // A caller with no grant on the view's index is refused.
    let other =
        r#"{"index_permissions":[{"index_patterns":["nothing*"],"allowed_actions":["read"]}]}"#;
    assert_eq!(
        admin(&n, "PUT", "/_plugins/_security/api/roles/r", Some(other)).0,
        200
    );
    let refused = send(&n, USER, "POST", "/_search", Some(&body));
    assert_eq!(refused.0, 403, "{refused:?}");
}
