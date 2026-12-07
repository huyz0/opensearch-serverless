use super::*;

#[test]
fn aliases_resolve_exactly() {
    for (name, user, want) in [
        ("", "u", "global_tenant"),
        ("global", "u", "global_tenant"),
        ("__global__", "u", "global_tenant"),
        ("private", "u", "u"),
        ("__user__", "u", "u"),
        ("Global", "u", "Global"),
        ("team", "u", "team"),
    ] {
        assert_eq!(resolve(name, user), want, "{name}");
    }
}

#[test]
fn writes_are_by_action_not_verb() {
    assert!(!writes("indices:data/read/search"));
    assert!(!writes("indices:monitor/stats"));
    for read in [
        "indices:admin/get",
        "indices:admin/exists",
        "indices:admin/mappings/get",
        "indices:admin/mappings/fields/get",
        "indices:admin/shards/search_shards",
        "indices:admin/validate/query",
        "indices:admin/analyze",
    ] {
        assert!(!read_only_refuses(Rule::Index(read), false), "{read}");
    }
    assert!(writes("indices:data/write/index"));
    assert!(writes("indices:admin/delete"));
}

#[test]
fn a_read_only_tenant_refuses_all_index_writes() {
    let read = Rule::Index("indices:data/read/search");
    let write = Rule::Index("indices:data/write/index");
    assert!(!read_only_refuses(read, false));
    assert!(read_only_refuses(write, false));
    assert!(read_only_refuses(Rule::Bulk, false));
    assert!(read_only_refuses(Rule::Body("indices:data/write/x"), false));
    assert!(!read_only_refuses(
        Rule::Body("indices:data/read/search"),
        false
    ));
    assert!(read_only_refuses(Rule::AllAccess, false));
    assert!(!read_only_refuses(Rule::AllAccess, true));
    assert!(!read_only_refuses(Rule::Open, false));
}

#[test]
fn a_private_name_cannot_supply_or_upgrade_shared_global_access() {
    use oss_coordinator::security::Kind;
    use oss_doc::mapping::json::parse;

    let mut config = Config::new();
    let who = Who::stored("global_tenant");
    assert_eq!(
        access(&config, who, RequestedTenant::Named("global"), View::OFF),
        Err(Refusal::Forbidden("global_tenant".to_owned()))
    );
    for (kind, name, text) in [
        (Kind::InternalUsers, "global_tenant", r#"{"hash":"h"}"#),
        (
            Kind::Roles,
            "reader",
            r#"{"tenant_permissions":[{"tenant_patterns":["global_tenant"],"allowed_actions":["kibana_all_read"]}]}"#,
        ),
        (
            Kind::RolesMapping,
            "reader",
            r#"{"users":["global_tenant"]}"#,
        ),
    ] {
        config.add(kind, name, &parse(text.as_bytes()).expect("json"));
    }
    assert_eq!(
        access(&config, who, RequestedTenant::Named("global"), View::OFF),
        Ok(Some(false))
    );
    for name in ["private", "__user__"] {
        assert_eq!(
            access(&config, who, RequestedTenant::Named(name), View::OFF),
            Err(Refusal::Unsupported)
        );
    }
    let admin = config.with_admin("global_tenant", "h");
    assert_eq!(
        access(&admin, who, RequestedTenant::Named("global"), View::OFF),
        Ok(Some(true))
    );
    assert_eq!(
        access(&admin, who, RequestedTenant::Named("private"), View::OFF),
        Err(Refusal::Unsupported)
    );
}
