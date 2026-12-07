//! docs/specs/security-parity AC-83: a user may carry a role of its own (an API token's permission
//! list), held with the roles its names map to, and a role is covered only by a creator that holds it.

use oss_coordinator::security::{Config, Kind, Role, Who};
use oss_doc::mapping::json::parse;

fn doc(text: &str) -> oss_doc::mapping::json::Json {
    parse(text.as_bytes()).expect("json")
}

fn role(text: &str) -> Role {
    Role::from_doc(&doc(text))
}

fn config() -> Config {
    let mut c = Config::new();
    c.add(Kind::InternalUsers, "u", &doc(r#"{"hash":"x"}"#));
    c.add(
        Kind::Roles,
        "r",
        &doc(r#"{"cluster_permissions":["cluster:monitor/health"],
            "index_permissions":[{"index_patterns":["logs-*"],"allowed_actions":["read"]}]}"#),
    );
    c.add(Kind::RolesMapping, "r", &doc(r#"{"backend_roles":["b"]}"#));
    c
}

const SEARCH: &str = "indices:data/read/search";

#[test]
fn an_inline_role_is_held_in_addition_to_the_mapped_roles() {
    let c = config();
    let backend = vec!["b".to_owned()];
    let inline = role(
        r#"{"cluster_permissions":["cluster:monitor/stats"],
            "index_permissions":[{"index_patterns":["docs"],"allowed_actions":["read"]}]}"#,
    );
    let plain = Who::token("t", &backend);
    let with = plain.with_permissions(&inline);
    assert!(!c.cluster_allows(plain, "cluster:monitor/stats"));
    assert!(c.cluster_allows(with, "cluster:monitor/stats"));
    assert!(c.cluster_allows(with, "cluster:monitor/health"));
    assert!(!c.indices_allow(plain, SEARCH, &["docs"]));
    assert!(c.indices_allow(with, SEARCH, &["docs"]));
    assert!(c.indices_allow(with, SEARCH, &["logs-1"]));
    assert!(!c.indices_allow(with, SEARCH, &["other"]));
    // A token with no backend roles holds only its own role.
    let none: Vec<String> = Vec::new();
    let alone = Who::token("t", &none).with_permissions(&inline);
    assert!(c.indices_allow(alone, SEARCH, &["docs"]));
    assert!(!c.indices_allow(alone, SEARCH, &["logs-1"]));
}

#[test]
fn a_role_is_covered_only_when_its_creator_holds_all_of_it() {
    let c = config();
    let u = Who::stored("u");
    let backend = vec!["b".to_owned()];
    let creator = Who::token("c", &backend);
    let inside = role(
        r#"{"cluster_permissions":["cluster:monitor/health"],
            "index_permissions":[{"index_patterns":["logs-1"],"allowed_actions":["read"]}]}"#,
    );
    assert!(c.allows_role(creator, &inside));
    assert!(
        !c.allows_role(u, &inside),
        "u holds nothing: no role maps to it"
    );
    for outside in [
        r#"{"cluster_permissions":["cluster:admin/settings/update"]}"#,
        r#"{"index_permissions":[{"index_patterns":["logs-*"],"allowed_actions":["write"]}]}"#,
        r#"{"index_permissions":[{"index_patterns":["other"],"allowed_actions":["read"]}]}"#,
        r#"{"tenant_permissions":[{"tenant_patterns":["t"],"allowed_actions":["kibana_all_read"]}]}"#,
    ] {
        assert!(!c.allows_role(creator, &role(outside)), "{outside}");
    }
}
