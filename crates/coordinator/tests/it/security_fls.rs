//! Field-level security by exclude list (docs/specs/security-complete/SPEC.md,
//! slice 8b): the fields a user's roles hide on a read of an index.

use oss_coordinator::security::{Config, Filter, Kind, Scope, Who};
use oss_doc::mapping::json::parse;

const SEARCH: &str = "indices:data/read/search";

fn doc(text: &str) -> oss_doc::mapping::json::Json {
    parse(text.as_bytes()).expect("json")
}

/// A config where user `u` holds each of `roles` (name, document).
fn config(roles: &[(&str, &str)]) -> Config {
    let mut c = Config::new();
    c.add(Kind::InternalUsers, "u", &doc(r#"{"hash":"x"}"#));
    for (name, body) in roles {
        c.add(Kind::Roles, name, &doc(body));
        c.add(Kind::RolesMapping, name, &doc(r#"{"users":["u"]}"#));
    }
    c
}

fn role(extra: &str) -> String {
    format!(
        r#"{{"index_permissions":[{{"index_patterns":["docs*"],"allowed_actions":["read"]{extra}}}]}}"#
    )
}

fn scope(c: &Config, indices: &[&str]) -> Option<Scope> {
    c.index_scope(Who::stored("u"), SEARCH, indices)
}

// docs/specs/security-complete AC-43
#[test]
fn an_exclude_list_names_the_hidden_fields() {
    let c = config(&[("r", &role(r#","fls":["~secret","~address.zip"]"#))]);
    assert_eq!(
        scope(&c, &["docs1"]),
        Some(Scope {
            query: None,
            hidden: vec!["address.zip".to_owned(), "secret".to_owned()],
            masked: Vec::new(),
        })
    );
}

// docs/specs/security-complete AC-46
#[test]
fn an_identity_without_fls_hides_nothing() {
    let c = config(&[("r", &role(""))]);
    assert_eq!(
        scope(&c, &["docs1"]),
        Some(Scope {
            query: None,
            hidden: Vec::new(),
            masked: Vec::new()
        })
    );
}

// docs/specs/security-complete AC-45
#[test]
fn permissions_with_different_exclude_lists_are_refused_together() {
    let a = config(&[
        ("ra", &role(r#","fls":["~a"]"#)),
        ("rb", &role(r#","fls":["~b"]"#)),
    ]);
    assert_eq!(scope(&a, &["docs1"]), None);
    let none = config(&[("ra", &role(r#","fls":["~a"]"#)), ("rb", &role(""))]);
    assert_eq!(scope(&none, &["docs1"]), None);
    let same = config(&[
        ("ra", &role(r#","fls":["~a"]"#)),
        ("rb", &role(r#","fls":["~a"]"#)),
    ]);
    assert_eq!(scope(&same, &["docs1"]).expect("agree").hidden, ["a"]);
}

// docs/specs/security-complete AC-45
#[test]
fn dls_and_fls_on_one_permission_both_apply() {
    let extra = r#","dls":"{\"term\":{\"o\":1}}","fls":["~secret"]"#;
    let c = config(&[("r", &role(extra))]);
    assert_eq!(
        scope(&c, &["docs1"]),
        Some(Scope {
            query: Some(r#"{"term":{"o":1}}"#.to_owned()),
            hidden: vec!["secret".to_owned()],
            masked: Vec::new(),
        })
    );
}

// docs/specs/security-complete AC-45
#[test]
fn include_lists_mixed_lists_and_masked_fields_grant_nothing() {
    for extra in [
        r#","fls":["visible"]"#,
        r#","fls":["visible","~secret"]"#,
        r#","masked_fields":[""]"#,
        r#","masked_fields":["ssn::MD5"]"#,
        r#","masked_fields":["ssn::/(x)\\1/::y"]"#,
        r#","masked_fields":["::SHA-256"]"#,
        r#","fls":["~secret"],"masked_fields":["ssn","a::b"]"#,
        r#","fls":["~sec*"]"#,
        r#","fls":["~s?cret"]"#,
        r#","fls":["~"]"#,
    ] {
        let c = config(&[("r", &role(extra))]);
        assert_eq!(scope(&c, &["docs1"]), None, "{extra}");
    }
}

// docs/specs/security-complete AC-45
#[test]
fn a_filter_alone_cannot_carry_hidden_fields() {
    let c = config(&[("r", &role(r#","fls":["~secret"]"#))]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        Filter::Refused
    );
}

// docs/specs/security-complete AC-45
#[test]
fn indices_with_different_hidden_fields_are_refused_together() {
    let two = r#"{"index_permissions":[
        {"index_patterns":["a*"],"allowed_actions":["read"],"fls":["~x"]},
        {"index_patterns":["b*"],"allowed_actions":["read"],"fls":["~y"]}]}"#;
    let c = config(&[("r", two)]);
    assert_eq!(scope(&c, &["a1"]).expect("a").hidden, ["x"]);
    assert_eq!(scope(&c, &["b1"]).expect("b").hidden, ["y"]);
    assert_eq!(scope(&c, &["a1", "b1"]), None);
}

// docs/specs/security-complete AC-60
#[test]
fn plain_masked_names_grant_and_are_sorted() {
    let c = config(&[(
        "r",
        &role(r#","masked_fields":["ssn","a.b"],"fls":["~secret"]"#),
    )]);
    let got = scope(&c, &["docs1"]).expect("plain names grant");
    assert_eq!(got.masked, ["a.b", "ssn"]);
    assert_eq!(got.hidden, ["secret"]);
}

// docs/specs/security-parity AC-6.1
#[test]
fn more_masked_entries_than_the_bound_grant_nothing() {
    let many = |n: usize| {
        (0..n)
            .map(|i| format!("\"f{i}\""))
            .collect::<Vec<_>>()
            .join(",")
    };
    let at = config(&[("r", &role(&format!(r#","masked_fields":[{}]"#, many(100))))]);
    assert!(scope(&at, &["docs1"]).is_some());
    let over = config(&[("r", &role(&format!(r#","masked_fields":[{}]"#, many(101))))]);
    assert_eq!(scope(&over, &["docs1"]), None);
}

// docs/specs/security-parity AC-6.1
#[test]
fn algorithm_regex_and_wildcard_masked_entries_grant_and_are_carried_whole() {
    let entries = ["a.*", r"card::/\d{4}-(\d{4})/::X-$1", "s?n", "ssn::SHA-256"];
    let list = entries.map(|e| format!("{e:?}")).join(",");
    let c = config(&[("r", &role(&format!(r#","masked_fields":[{list}]"#)))]);
    let got = scope(&c, &["docs1"]).expect("entries grant");
    let mut want: Vec<String> = entries.iter().map(|e| (*e).to_owned()).collect();
    want.sort();
    assert_eq!(got.masked, want);
}

// docs/specs/security-complete AC-61
#[test]
fn permissions_with_different_masked_fields_are_refused_together() {
    let a = config(&[
        ("ra", &role(r#","masked_fields":["a"]"#)),
        ("rb", &role(r#","masked_fields":["b"]"#)),
    ]);
    assert_eq!(scope(&a, &["docs1"]), None);
    let none = config(&[
        ("ra", &role(r#","masked_fields":["a"]"#)),
        ("rb", &role("")),
    ]);
    assert_eq!(scope(&none, &["docs1"]), None);
    let same = config(&[
        ("ra", &role(r#","masked_fields":["a","a"]"#)),
        ("rb", &role(r#","masked_fields":["a"]"#)),
    ]);
    assert_eq!(scope(&same, &["docs1"]).expect("agree").masked, ["a"]);
    // A plain filter cannot carry the masking.
    let c = config(&[("r", &role(r#","masked_fields":["a"]"#))]);
    assert_eq!(
        c.index_filter(Who::stored("u"), SEARCH, &["docs1"]),
        oss_coordinator::security::Filter::Refused
    );
}
