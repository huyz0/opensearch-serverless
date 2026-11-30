//! Document-level security (docs/specs/security-complete/SPEC.md, slice 8a):
//! the filter a user's roles put on a read of an index.

use oss_coordinator::security::{Config, Filter, Kind, Who};
use oss_doc::mapping::json::parse;

fn doc(text: &str) -> oss_doc::mapping::json::Json {
    parse(text.as_bytes()).expect("json")
}

const SEARCH: &str = "indices:data/read/search";
const OWNED: &str = r#"{"term":{"owner":"${user.name}"}}"#;

/// A config where user `u` holds each of `roles` (name, document).
fn config(user: &str, roles: &[(&str, &str)]) -> Config {
    let mut c = Config::new();
    c.add(Kind::InternalUsers, user, &doc(r#"{"hash":"x"}"#));
    for (name, body) in roles {
        c.add(Kind::Roles, name, &doc(body));
        let users = format!(r#"{{"users":[{}]}}"#, serde_quote(user));
        c.add(Kind::RolesMapping, name, &doc(&users));
    }
    c
}

fn serde_quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn role_with(extra: &str) -> String {
    format!(
        r#"{{"index_permissions":[{{"index_patterns":["docs*"],"allowed_actions":["read"]{extra}}}]}}"#
    )
}

fn dls(query: &str) -> String {
    role_with(&format!(r#","dls":{}"#, serde_quote(query)))
}

// docs/specs/security-complete AC-39
#[test]
fn a_dls_role_filters_its_reads_by_its_query() {
    let c = config("u", &[("r", &dls(OWNED))]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        Filter::Query(r#"{"term":{"owner":"u"}}"#.to_owned())
    );
}

// docs/specs/security-complete AC-39
#[test]
fn an_unfiltered_role_lifts_the_filter() {
    let c = config("u", &[("r", &dls(OWNED)), ("all", &role_with(""))]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        Filter::None
    );
}

// docs/specs/security-complete AC-39
#[test]
fn two_dls_queries_are_or_ed() {
    let a = dls(r#"{"term":{"a":1}}"#);
    let b = dls(r#"{"term":{"b":2}}"#);
    let c = config("u", &[("ra", &a), ("rb", &b)]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        Filter::Query(
            r#"{"bool":{"should":[{"term":{"a":1}},{"term":{"b":2}}],"minimum_should_match":1}}"#
                .to_owned()
        )
    );
}

// docs/specs/security-complete AC-40
#[test]
fn a_user_name_with_a_quote_cannot_change_the_filter() {
    let name = r#"x"}},{"match_all":{}},{"term":{"y":""#;
    let c = config(name, &[("r", &dls(OWNED))]);
    let Filter::Query(q) = c.index_filter(Who::stored(name), SEARCH, &["docs1"]) else {
        panic!("a filter");
    };
    let parsed = doc(&q);
    let term = parsed.get("term").expect("still one term query");
    assert_eq!(
        term.get("owner"),
        Some(&oss_doc::mapping::json::Json::Str(name.to_owned()))
    );
}

// docs/specs/security-complete AC-40
#[test]
fn the_roles_variable_is_a_list_of_escaped_strings() {
    let q = r#"{"terms":{"team":[${user.roles}]}}"#;
    let c = config("u", &[("r", &dls(q))]);
    let backend = ["a".to_owned(), "b\"c".to_owned()];
    let who = Who::token("u", &backend);
    let mut c = c;
    c.add(Kind::RolesMapping, "r", &doc(r#"{"backend_roles":["a"]}"#));
    assert_eq!(
        c.index_filter(who, SEARCH, &["docs1"]),
        Filter::Query(r#"{"terms":{"team":["a","b\"c"]}}"#.to_owned())
    );
}

// docs/specs/security-complete AC-40
#[test]
fn an_unknown_variable_or_unparseable_dls_is_refused() {
    for bad in [
        r#"{"term":{"o":"${user.attrs.dept}"}}"#,
        r#"{"term":{"o":"${nothing}"}}"#,
        "not json",
        r#"{"term":"#,
    ] {
        let c = config("u", &[("r", &dls(bad))]);
        assert_eq!(
            c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
            Filter::Refused,
            "{bad}"
        );
    }
}

// docs/specs/security-complete AC-41
#[test]
fn a_dls_grant_is_not_a_grant_for_the_routes_that_cannot_filter() {
    let c = config("u", &[("r", &dls(OWNED))]);
    assert!(!c.indices_allow(Who::stored("u"), SEARCH, &["docs1"]));
    assert!(!c.indices_allow(Who::stored("u"), "indices:data/read/get", &["docs1"]));
}

// docs/specs/security-complete AC-41
#[test]
fn fls_and_masking_still_grant_nothing() {
    for extra in [r#","fls":["~secret"]"#, r#","masked_fields":["ssn"]"#] {
        let c = config("u", &[("r", &role_with(extra))]);
        assert_eq!(
            c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
            Filter::Refused,
            "{extra}"
        );
    }
    let both = role_with(&format!(
        r#","dls":{},"fls":["~secret"]"#,
        serde_quote(OWNED)
    ));
    let c = config("u", &[("r", &both)]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        Filter::Refused
    );
}

// docs/specs/security-complete AC-41
#[test]
fn an_index_no_role_covers_is_refused() {
    let c = config("u", &[("r", &dls(OWNED))]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["other"]),
        Filter::Refused
    );
    assert_eq!(
        c.index_filter(Who::stored("nobody"), SEARCH, &["docs1"]),
        Filter::Refused
    );
}

// docs/specs/security-complete AC-42
#[test]
fn indices_with_different_filters_are_refused_together() {
    let a = r#"{"index_permissions":[
        {"index_patterns":["a*"],"allowed_actions":["read"],"dls":"{\"term\":{\"x\":1}}"},
        {"index_patterns":["b*"],"allowed_actions":["read"]}]}"#;
    let c = config("u", &[("r", a)]);
    assert!(matches!(
        c.index_filter(Who::stored("u"), SEARCH, &["a1"]),
        Filter::Query(_)
    ));
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["b1"]),
        Filter::None
    );
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["a1", "b1"]),
        Filter::Refused
    );
}

// docs/specs/security-complete AC-42
#[test]
fn an_oversized_filter_is_refused() {
    let big = format!(r#"{{"terms":{{"f":["{}"]}}}}"#, "x".repeat(70_000));
    let c = config("u", &[("r", &dls(&big))]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        Filter::Refused
    );
}

// docs/specs/security-complete AC-42
#[test]
fn a_template_that_expands_past_the_bound_is_refused() {
    let many = format!(
        r#"{{"terms":{{"f":[{}"z"]}}}}"#,
        "${user.roles},".repeat(5_000)
    );
    let backend: Vec<String> = (0..64).map(|i| format!("{i:0>200}")).collect();
    let mut c = config("u", &[("r", &dls(&many))]);
    let mapping = format!(r#"{{"backend_roles":["{}"]}}"#, backend[0]);
    c.add(Kind::RolesMapping, "r", &doc(&mapping));
    assert_eq!(
        c.index_filter(Who::token("u", &backend), SEARCH, &["docs1"]),
        Filter::Refused
    );
}

// docs/specs/security-complete AC-40
#[test]
fn a_variable_is_only_taken_where_its_value_cannot_restructure_the_query() {
    let backend = ["x".to_owned()];
    for bad in [
        r#"{"term":{"uid":${user.name}}}"#,
        r#"{"term":{"uid":"${user.roles}"}}"#,
    ] {
        let mut c = config("u", &[("r", &dls(bad))]);
        c.add(
            Kind::RolesMapping,
            "r",
            &doc(r#"{"backend_roles":["x"],"users":["u"]}"#),
        );
        assert_eq!(
            c.index_filter(Who::token("u", &backend), SEARCH, &["docs1"]),
            Filter::Refused,
            "{bad}"
        );
        assert_eq!(
            c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
            Filter::Refused,
            "{bad}"
        );
    }
}

// docs/specs/security-complete AC-42
#[test]
fn a_filter_is_accepted_up_to_the_bound_and_refused_one_byte_past_it() {
    let bound = oss_coordinator::security::MAX_FILTER_BYTES;
    let query_of = |len: usize| {
        let base = r#"{"terms":{"f":[""]}}"#.len();
        format!(r#"{{"terms":{{"f":["{}"]}}}}"#, "x".repeat(len - base))
    };
    let at = config("u", &[("r", &dls(&query_of(bound)))]);
    assert!(
        matches!(
            at.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
            Filter::Query(q) if q.len() == bound
        ),
        "a filter of exactly the bound is carried"
    );
    let past = config("u", &[("r", &dls(&query_of(bound + 1)))]);
    assert_eq!(
        past.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        Filter::Refused
    );
    let small = config("u", &[("r", &dls(&query_of(5_000)))]);
    assert!(matches!(
        small.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        Filter::Query(_)
    ));
}

// docs/specs/security-complete AC-42
#[test]
fn indices_with_the_same_filter_are_read_together() {
    let c = config("u", &[("r", &dls(OWNED))]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["docs1", "docs2", "docs3"]),
        Filter::Query(r#"{"term":{"owner":"u"}}"#.to_owned())
    );
}
