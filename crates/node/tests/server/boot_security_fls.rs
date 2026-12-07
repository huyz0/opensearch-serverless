//! docs/specs/security-complete slice 8b: field-level security by exclude
//! list on a booted node: hits lose the hidden fields, and a request that
//! could still reveal one is refused.

use super::boot_security_dls::{USER, admin, node_with, send, total};
use oss_testkit::TempDir;

const HIDE_SECRET: &str = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],"fls":["~secret"]}]}"#;

fn search(n: &oss_node::boot::Node, body: &str) -> (u16, String) {
    send(n, USER, "POST", "/docs/_search", Some(body))
}

// docs/specs/security-complete AC-43
#[test]
fn a_fls_role_gets_hits_without_its_hidden_fields() {
    let dir = TempDir::new("boot-fls");
    let n = node_with(&dir, HIDE_SECRET);
    let r = search(&n, r#"{"track_total_hits":true}"#);
    assert_eq!(r.0, 200, "{r:?}");
    assert_eq!(total(&r.1), 3, "{r:?}");
    assert!(!r.1.contains("secret"), "{r:?}");
    assert!(r.1.contains(r#""owner":"u""#), "{r:?}");
    // The caller's own source filters cannot bring it back.
    let on = search(&n, r#"{"_source":true}"#);
    assert_eq!(on.0, 200, "{on:?}");
    assert!(!on.1.contains("secret"), "{on:?}");
    let owner_only = search(&n, r#"{"_source":["owner"]}"#);
    assert_eq!(owner_only.0, 200, "{owner_only:?}");
    assert!(!owner_only.1.contains("secret"), "{owner_only:?}");
    let all = admin(&n, "POST", "/docs/_search", Some("{}"));
    assert!(all.1.contains(r#""secret":"s1""#), "{all:?}");
}

// docs/specs/security-complete AC-43
#[test]
fn a_fls_role_counts_all_its_documents() {
    let dir = TempDir::new("boot-fls-count");
    let n = node_with(&dir, HIDE_SECRET);
    let r = send(&n, USER, "POST", "/docs/_count", Some("{}"));
    assert_eq!(r.0, 200, "{r:?}");
    assert!(r.1.contains(r#""count":3"#), "{r:?}");
}

// docs/specs/security-complete AC-43
#[test]
fn a_caller_source_filter_cannot_bring_a_hidden_field_back() {
    let dir = TempDir::new("boot-fls-source");
    let n = node_with(&dir, HIDE_SECRET);
    for body in [
        r#"{"_source":["owner","secret"]}"#,
        r#"{"_source":{"includes":["*"]}}"#,
        r#"{"_source":{"includes":["sec*"]}}"#,
    ] {
        let r = search(&n, body);
        assert_eq!(r.0, 403, "{body}: {r:?}");
    }
}

// docs/specs/security-complete AC-44
#[test]
fn a_request_that_names_a_hidden_field_is_refused() {
    let dir = TempDir::new("boot-fls-names");
    let n = node_with(&dir, HIDE_SECRET);
    for body in [
        r#"{"query":{"term":{"secret":"s1"}}}"#,
        r#"{"query":{"exists":{"field":"secret"}}}"#,
        r#"{"sort":[{"secret":"asc"}]}"#,
        r#"{"size":0,"aggs":{"t":{"terms":{"field":"secret"}}}}"#,
        r#"{"query":{"wildcard":{"sec*":"s1"}}}"#,
    ] {
        let r = search(&n, body);
        assert_eq!(r.0, 403, "{body}: {r:?}");
        assert!(!r.1.contains(r#""s1""#), "{body}: {r:?}");
    }
    for target in [
        "/docs/_search?q=secret:s1",
        "/docs/_search?q=s1",
        "/docs/_search?q=s1&df=owner",
        "/docs/_search?sort=secret:asc",
        "/docs/_search?_source_includes=secret",
    ] {
        let r = send(&n, USER, "GET", target, None);
        assert_eq!(r.0, 403, "{target}: {r:?}");
    }
    let count = send(
        &n,
        USER,
        "POST",
        "/docs/_count",
        Some(r#"{"query":{"term":{"secret":"s1"}}}"#),
    );
    assert_eq!(count.0, 403, "{count:?}");
}

// docs/specs/security-complete AC-44
#[test]
fn a_request_that_could_return_values_another_way_is_refused() {
    let dir = TempDir::new("boot-fls-other-ways");
    let n = node_with(&dir, HIDE_SECRET);
    for body in [
        r#"{"docvalue_fields":["owner"]}"#,
        r#"{"fields":["owner"]}"#,
        r#"{"stored_fields":["owner"]}"#,
        r#"{"script_fields":{"x":{"script":"1"}}}"#,
        r#"{"highlight":{"fields":{"owner":{}}}}"#,
        r#"{"runtime_mappings":{"x":{"type":"keyword"}}}"#,
    ] {
        let r = search(&n, body);
        assert_eq!(r.0, 403, "{body}: {r:?}");
    }
    // Term vectors would answer a hidden field's terms.
    let vectors = send(&n, USER, "GET", "/docs/_termvectors/1", None);
    assert_eq!(vectors.0, 403, "{vectors:?}");
    // docs/specs/mtermvectors AC-7: every item fails likewise.
    let multi = send(&n, USER, "POST", "/docs/_mtermvectors?ids=1,2", None);
    assert_eq!(multi.0, 200, "{multi:?}");
    let v: serde_json::Value = serde_json::from_str(&multi.1).expect("json");
    for item in v["docs"].as_array().expect("docs") {
        assert_eq!(item["error"]["type"], "security_exception", "{multi:?}");
    }
}

// docs/specs/security-complete AC-44
#[test]
fn a_request_over_visible_fields_is_served() {
    let dir = TempDir::new("boot-fls-visible");
    let n = node_with(&dir, HIDE_SECRET);
    let r = search(
        &n,
        r#"{"track_total_hits":true,"query":{"term":{"owner":"u"}},"sort":[{"n":"asc"}],"size":5}"#,
    );
    assert_eq!(r.0, 200, "{r:?}");
    assert_eq!(total(&r.1), 2, "{r:?}");
    let agg = search(&n, r#"{"size":0,"aggs":{"s":{"sum":{"field":"n"}}}}"#);
    assert_eq!(agg.0, 200, "{agg:?}");
    assert!(agg.1.contains(r#""value":7.0"#), "{agg:?}");
}

// docs/specs/security-complete AC-45
#[test]
fn dls_and_fls_on_one_permission_both_apply() {
    let dir = TempDir::new("boot-fls-dls");
    let both = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],
        "dls":"{\"term\":{\"owner\":\"${user.name}\"}}","fls":["~secret"]}]}"#;
    let n = node_with(&dir, both);
    let r = search(&n, r#"{"track_total_hits":true}"#);
    assert_eq!(r.0, 200, "{r:?}");
    assert_eq!(total(&r.1), 2, "{r:?}");
    assert!(!r.1.contains("secret"), "{r:?}");
}

// docs/specs/security-complete AC-45
#[test]
fn include_lists_and_masked_fields_grant_nothing() {
    for extra in [r#""fls":["owner"]"#, r#""masked_fields":["secret::MD5"]"#] {
        let dir = TempDir::new("boot-fls-include");
        let role = format!(
            r#"{{"index_permissions":[{{"index_patterns":["docs*"],"allowed_actions":["read"],{extra}}}]}}"#
        );
        let n = node_with(&dir, &role);
        let r = search(&n, "{}");
        assert_eq!(r.0, 403, "{extra}: {r:?}");
    }
}

// docs/specs/security-complete AC-46
#[test]
fn an_identity_without_fls_is_unchanged() {
    let dir = TempDir::new("boot-fls-none");
    let plain =
        r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"]}]}"#;
    let n = node_with(&dir, plain);
    let r = search(
        &n,
        r#"{"query":{"term":{"secret":"s1"}},"track_total_hits":true}"#,
    );
    assert_eq!(r.0, 200, "{r:?}");
    assert_eq!(total(&r.1), 1, "{r:?}");
    assert!(r.1.contains(r#""secret":"s1""#), "{r:?}");
}

// docs/specs/security-complete AC-44
#[test]
fn a_query_that_can_search_every_field_is_refused() {
    let dir = TempDir::new("boot-fls-all-fields");
    let n = node_with(&dir, HIDE_SECRET);
    for body in [
        r#"{"query":{"query_string":{"query":"s1"}}}"#,
        r#"{"query":{"query_string":{"query":"s\\ecret:s1"}}}"#,
        r#"{"query":{"query_string":{"query":"sec*:s1"}}}"#,
        r#"{"query":{"simple_query_string":{"query":"s1"}}}"#,
        r#"{"query":{"multi_match":{"query":"s1"}}}"#,
        r#"{"query":{"more_like_this":{"like":"s1"}}}"#,
        r#"{"query":{"wrapper":{"query":"eyJ0ZXJtIjp7InNlY3JldCI6InMxIn19"}}}"#,
    ] {
        let r = search(&n, body);
        assert_eq!(r.0, 403, "{body}: {r:?}");
    }
    // A match whose text merely contains the name is a visible-field search.
    let ok = search(
        &n,
        r#"{"query":{"match":{"owner":{"query":"the secret"}}}}"#,
    );
    assert_eq!(ok.0, 200, "{ok:?}");
}

// docs/specs/security-complete AC-44
//
// "Quickly" is measured against a request of the same size that has no wildcard, taken on the
// same node at the same moment: a wall-clock bound failed under a loaded CI runner (15 s for a
// request that takes 0.7 s alone), while a pattern that backtracks costs minutes, which no
// load explains.
#[test]
fn a_hostile_wildcard_is_refused_quickly() {
    let dir = TempDir::new("boot-fls-glob");
    let n = node_with(&dir, HIDE_SECRET);
    let timed = |body: &str| {
        let started = std::time::Instant::now();
        let r = search(&n, body);
        (r, started.elapsed())
    };
    let plain = format!(
        r#"{{"query":{{"term":{{"{}z":"x"}}}}}}"#,
        "a".repeat(100_000)
    );
    let (_, baseline) = timed(&plain);
    let slack = baseline * 20 + std::time::Duration::from_secs(2);
    let stars = format!("{}z", "*".repeat(100_000));
    let body = format!(r#"{{"query":{{"wildcard":{{"{stars}":"x"}}}}}}"#);
    let (r, took) = timed(&body);
    // Refused either by the field check or by the JSON name-length bound.
    assert!(matches!(r.0, 400 | 403), "{}", &r.1[..r.1.len().min(200)]);
    assert!(took < slack, "{took:?} against a baseline of {baseline:?}");
    let interleaved = format!("{}z", "*a".repeat(5_000));
    let body = format!(r#"{{"query":{{"wildcard":{{"{interleaved}":"x"}}}}}}"#);
    let (r, took) = timed(&body);
    assert_ne!(r.0, 500, "{}", &r.1[..r.1.len().min(200)]);
    assert!(took < slack, "{took:?} against a baseline of {baseline:?}");
}

// docs/specs/security-complete AC-44
#[test]
fn inner_hits_and_top_hits_are_refused_while_a_field_is_hidden() {
    let dir = TempDir::new("boot-fls-inner");
    let n = node_with(&dir, HIDE_SECRET);
    for body in [
        r#"{"aggs":{"a":{"top_hits":{}}}}"#,
        r#"{"query":{"nested":{"path":"x","query":{"match_all":{}},"inner_hits":{}}}}"#,
        r#"{"collapse":{"field":"owner"}}"#,
        r#"{"explain":true}"#,
        r#"{"suggest":{"s":{"text":"a"}}}"#,
        r#"{"rescore":{"query":{"rescore_query":{"match_all":{}}}}}"#,
        r#"{"pit":{"id":"x"}}"#,
    ] {
        let r = search(&n, body);
        assert_eq!(r.0, 403, "{body}: {r:?}");
    }
}

const MASK_SECRET: &str = r#"{"index_permissions":[{"index_patterns":["docs*"],"allowed_actions":["read"],"masked_fields":["secret"]}]}"#;

// docs/specs/security-complete AC-60
#[test]
fn a_masked_field_is_returned_as_its_digest() {
    let dir = TempDir::new("boot-mask");
    let n = node_with(&dir, MASK_SECRET);
    let r = search(&n, r#"{"track_total_hits":true,"sort":[{"n":"asc"}]}"#);
    assert_eq!(r.0, 200, "{r:?}");
    assert_eq!(total(&r.1), 3, "{r:?}");
    let v: serde_json::Value = serde_json::from_str(&r.1).expect("json");
    let hits = v["hits"]["hits"].as_array().expect("hits");
    let digests: Vec<&str> = hits
        .iter()
        .map(|h| h["_source"]["secret"].as_str().expect("masked"))
        .collect();
    for d in &digests {
        assert_eq!(d.len(), 64, "{d}");
        assert!(d.bytes().all(|b| b.is_ascii_hexdigit()), "{d}");
    }
    assert!(!r.1.contains("\"s1\"") && !r.1.contains("\"s2\""), "{r:?}");
    assert_eq!(hits[0]["_source"]["owner"], "u");
    // A source filter naming the masked field is refused; one that does not is served.
    let named = search(&n, r#"{"_source":["secret","owner"]}"#);
    assert_eq!(named.0, 403, "{named:?}");
    let only = search(&n, r#"{"_source":["owner"]}"#);
    assert_eq!(only.0, 200, "{only:?}");
    assert!(!only.1.contains("secret"), "{only:?}");
    // The same value masks the same way on every request.
    let again = search(&n, r#"{"sort":[{"n":"asc"}]}"#);
    let w: serde_json::Value = serde_json::from_str(&again.1).expect("json");
    assert_eq!(w["hits"]["hits"][0]["_source"]["secret"], digests[0]);
    let admin_view = admin(&n, "POST", "/docs/_search", Some("{}"));
    assert!(admin_view.1.contains(r#""secret":"s1""#), "{admin_view:?}");
}

// docs/specs/security-parity AC-6.3
#[test]
fn an_algorithm_a_regex_and_a_wildcard_mask_as_stock_entries_say() {
    let role = |entry: &str| {
        format!(
            r#"{{"index_permissions":[{{"index_patterns":["docs*"],"allowed_actions":["read"],"masked_fields":["{entry}"]}}]}}"#
        )
    };
    for (entry, want) in [
        ("secret::SHA-256", 64),
        ("secret::SHA-512", 128),
        ("sec*", 64),
    ] {
        let dir = TempDir::new("boot-mask-algo");
        let n = node_with(&dir, &role(entry));
        let r = search(&n, r#"{"sort":[{"n":"asc"}]}"#);
        assert_eq!(r.0, 200, "{entry}: {r:?}");
        let v: serde_json::Value = serde_json::from_str(&r.1).expect("json");
        let got = v["hits"]["hits"][0]["_source"]["secret"]
            .as_str()
            .expect("masked");
        assert_eq!(got.len(), want, "{entry}: {got}");
        assert!(!r.1.contains("\"s1\""), "{entry}: {r:?}");
        // A request naming the field (by its pattern) is still refused.
        let named = search(&n, r#"{"query":{"term":{"secret":"s1"}}}"#);
        assert_eq!(named.0, 403, "{entry}: {named:?}");
    }
    let dir = TempDir::new("boot-mask-regex");
    let n = node_with(&dir, &role(r"secret::/s/::#"));
    let r = search(&n, r#"{"sort":[{"n":"asc"}]}"#);
    assert_eq!(r.0, 200, "{r:?}");
    let v: serde_json::Value = serde_json::from_str(&r.1).expect("json");
    assert_eq!(v["hits"]["hits"][0]["_source"]["secret"], "#1", "{r:?}");
}

// docs/specs/security-complete AC-61
#[test]
fn a_request_that_names_a_masked_field_is_refused() {
    let dir = TempDir::new("boot-mask-names");
    let n = node_with(&dir, MASK_SECRET);
    for body in [
        r#"{"query":{"term":{"secret":"s1"}}}"#,
        r#"{"sort":[{"secret":"asc"}]}"#,
        r#"{"size":0,"aggs":{"t":{"terms":{"field":"secret"}}}}"#,
        r#"{"aggs":{"a":{"top_hits":{}}}}"#,
        r#"{"docvalue_fields":["owner"]}"#,
    ] {
        let r = search(&n, body);
        assert_eq!(r.0, 403, "{body}: {r:?}");
    }
    let r = send(&n, USER, "GET", "/docs/_search?q=secret:s1", None);
    assert_eq!(r.0, 403, "{r:?}");
}

// docs/specs/security-complete AC-61
#[test]
fn a_masked_grant_is_refused_the_routes_that_cannot_mask() {
    let dir = TempDir::new("boot-mask-routes");
    let n = node_with(&dir, MASK_SECRET);
    for (method, target, body) in [
        ("GET", "/docs/_doc/1", None),
        ("GET", "/docs/_source/1", None),
        ("POST", "/_msearch", Some("{\"index\":\"docs\"}\n{}\n")),
    ] {
        let r = send(&n, USER, method, target, body);
        assert_eq!(r.0, 403, "{method} {target}: {r:?}");
    }
    let count = send(&n, USER, "POST", "/docs/_count", Some("{}"));
    assert_eq!(count.0, 200, "{count:?}");
}
