//! Tenant access from roles (docs/specs/security-complete slice 10).

use oss_coordinator::security::{Config, Kind, Who, authinfo};
use oss_doc::mapping::json::parse;
use serde_json::{Value, json};

fn doc(text: &str) -> oss_doc::mapping::json::Json {
    parse(text.as_bytes()).expect("json")
}

fn config() -> Config {
    let mut c = Config::new().with_admin("admin", "$2b$04$h");
    for t in ["alpha", "beta", "gamma", "team-a", "team-b"] {
        c.add(Kind::Tenants, t, &doc("{}"));
    }
    c.add(
        Kind::Roles,
        "reader",
        &doc(r#"{"tenant_permissions":[{"tenant_patterns":["team-*"],"allowed_actions":["kibana_all_read"]}]}"#),
    );
    c.add(
        Kind::Roles,
        "writer",
        &doc(r#"{"tenant_permissions":[{"tenant_patterns":["team-a","alpha"],"allowed_actions":["kibana_all_write"]},{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_read"]}]}"#),
    );
    c.add(
        Kind::Roles,
        "nothing",
        &doc(r#"{"tenant_permissions":[{"tenant_patterns":["beta"],"allowed_actions":[]}]}"#),
    );
    c.add(
        Kind::Roles,
        "wild",
        &doc(r#"{"tenant_permissions":[{"tenant_patterns":["gam?a"],"allowed_actions":["*"]}]}"#),
    );
    for user in ["r", "w", "rw", "n", "x"] {
        c.add(Kind::InternalUsers, user, &doc(r#"{"hash":"h"}"#));
    }
    for (role, users) in [
        ("reader", r#"["r","rw"]"#),
        ("writer", r#"["w","rw"]"#),
        ("nothing", r#"["n"]"#),
        ("wild", r#"["x"]"#),
    ] {
        c.add(
            Kind::RolesMapping,
            role,
            &doc(&format!(r#"{{"users":{users}}}"#)),
        );
    }
    c
}

fn access(c: &Config, who: &str) -> Vec<(String, bool)> {
    c.tenant_access(Who::stored(who))
}

// docs/specs/security-complete AC-54
#[test]
fn a_role_pattern_grants_matching_tenants_and_the_write_flag() {
    let c = config();
    let own = |u: &str| (u.to_owned(), true);
    let t = |n: &str, w: bool| (n.to_owned(), w);
    assert_eq!(
        access(&c, "r"),
        [own("r"), t("team-a", false), t("team-b", false)]
    );
    assert_eq!(
        access(&c, "w"),
        [
            t("alpha", true),
            t("global_tenant", false),
            t("team-a", true),
            own("w")
        ]
    );
    // One read grant and one write grant of one tenant: writable.
    assert_eq!(
        access(&c, "rw"),
        [
            t("alpha", true),
            t("global_tenant", false),
            own("rw"),
            t("team-a", true),
            t("team-b", false)
        ]
    );
    // An empty action list, a pattern naming no stored tenant, grants nothing.
    assert_eq!(access(&c, "n"), [own("n")]);
    assert_eq!(access(&c, "x"), [t("gamma", true), own("x")]);
    assert_eq!(access(&c, "nobody"), [own("nobody")]);
    let admin = access(&c, "admin");
    assert!(admin.iter().all(|(_, w)| *w));
    for name in ["admin", "admin_tenant", "global_tenant", "alpha", "team-b"] {
        assert!(admin.iter().any(|(n, _)| n == name), "{name}");
    }
}

// docs/specs/security-complete AC-54
#[test]
fn a_token_identity_gets_its_roles_tenants() {
    let c = config();
    let backend = ["w".to_owned()];
    let mut c = c;
    c.add(
        Kind::RolesMapping,
        "writer",
        &doc(r#"{"backend_roles":["w"]}"#),
    );
    let got = c.tenant_access(Who::token("jwtuser", &backend));
    assert!(got.contains(&("alpha".to_owned(), true)), "{got:?}");
    assert!(got.contains(&("jwtuser".to_owned(), true)), "{got:?}");
}

// docs/specs/security-complete AC-54
#[test]
fn authinfo_tenants_are_unchanged() {
    let c = config();
    let v: Value = serde_json::from_str(&authinfo(&c, "r")).expect("json");
    assert_eq!(v["tenants"], json!({"r": true}));
}
