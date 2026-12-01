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
fn dashboards_indices_are_recognised_by_name_and_wildcard() {
    for yes in [
        ".kibana",
        ".kibana_1_x",
        "a,.kibana_1",
        ".kib*",
        ".*",
        "*",
        "?kibana",
        "_all",
        "",
        "-.kibana",
    ] {
        assert!(may_touch(yes), "{yes}");
    }
    for no in ["docs", "docs*", "a,b", ".other", ".kiba_x*", "my-alias-ish"] {
        assert!(!may_touch(no), "{no}");
    }
}

#[test]
fn writes_are_by_action_not_verb() {
    assert!(!writes("indices:data/read/search"));
    assert!(!writes("indices:monitor/stats"));
    assert!(writes("indices:data/write/index"));
    assert!(writes("indices:admin/delete"));
}

#[test]
fn a_read_only_tenant_refuses_writes_it_cannot_place() {
    let read = Rule::Index("indices:data/read/search");
    let write = Rule::Index("indices:data/write/index");
    assert!(!read_only_refuses(read, Some(".kibana"), false));
    assert!(read_only_refuses(write, Some(".kibana_1"), false));
    assert!(!read_only_refuses(write, Some("docs"), false));
    assert!(read_only_refuses(write, None, false));
    assert!(read_only_refuses(Rule::Bulk, None, false));
    assert!(read_only_refuses(
        Rule::Body("indices:data/write/x"),
        None,
        false
    ));
    assert!(!read_only_refuses(
        Rule::Body("indices:data/read/search"),
        None,
        false
    ));
    assert!(read_only_refuses(Rule::AllAccess, None, false));
    assert!(!read_only_refuses(Rule::AllAccess, None, true));
    assert!(!read_only_refuses(Rule::Open, None, false));
}
