//! docs/specs/custom-analyzers: `_analyze` over an index's own analysis.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use super::boot_custom_analyzers::{CREATE, boot, call};
use oss_testkit::TempDir;

// AC-7
#[test]
fn analyze_runs_an_index_analyzer_by_name() {
    let dir = TempDir::new("boot-custom-analyze-name");
    let node = boot(dir.path());
    assert_eq!(call(&node, "PUT", "/a", Some(CREATE)).status, 200);
    let r = call(
        &node,
        "POST",
        "/a/_analyze",
        Some(r#"{"analyzer":"folding","text":"The Café & Bar"}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r.text();
    for want in [r#""token":"cafe""#, r#""token":"and""#, r#""token":"bar""#] {
        assert!(body.contains(want), "{want} in {body}");
    }
    assert!(!body.contains(r#""token":"the""#), "{body}");
    let r = call(
        &node,
        "POST",
        "/a/_analyze",
        Some(r#"{"analyzer":"nope","text":"x"}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
}

// AC-8
#[test]
fn analyze_builds_an_inline_chain() {
    let dir = TempDir::new("boot-custom-analyze-inline");
    let node = boot(dir.path());
    let ok = |body: &str| {
        let r = call(&node, "POST", "/_analyze", Some(body));
        assert_eq!(r.status, 200, "{body}: {}", r.text());
        r.text()
    };
    let t = ok(
        r#"{"tokenizer":"whitespace","filter":["lowercase",{"type":"length","min":3}],"text":"Ab CDE Fghi"}"#,
    );
    assert!(
        t.contains(r#""token":"cde""#) && t.contains(r#""token":"fghi""#),
        "{t}"
    );
    assert!(!t.contains(r#""token":"ab""#), "{t}");
    let t = ok(
        r#"{"tokenizer":{"type":"pattern","pattern":"-"},"char_filter":[{"type":"mapping","mappings":["x => y"]}],"text":"ax-bx"}"#,
    );
    assert!(
        t.contains(r#""token":"ay""#) && t.contains(r#""token":"by""#),
        "{t}"
    );
    for bad in [
        r#"{"tokenizer":"nope","text":"x"}"#,
        r#"{"filter":["lowercase"],"text":"x"}"#,
        r#"{"analyzer":"standard","tokenizer":"keyword","text":"x"}"#,
        r#"{"tokenizer":{"type":"pattern","bogus":1},"text":"x"}"#,
    ] {
        let r = call(&node, "POST", "/_analyze", Some(bad));
        assert_eq!(r.status, 400, "{bad}: {}", r.text());
    }
}

// AC-8: the inline bounds hold exactly.
#[test]
fn analyze_inline_bounds_are_exact() {
    let dir = TempDir::new("boot-custom-analyze-bounds");
    let node = boot(dir.path());
    let run = |body: String| call(&node, "POST", "/_analyze", Some(&body)).status;
    let lower = |n: usize| vec![r#""lowercase""#; n].join(",");
    assert_eq!(
        run(format!(
            r#"{{"tokenizer":"keyword","filter":[{}],"text":"X"}}"#,
            lower(32)
        )),
        200
    );
    assert_eq!(
        run(format!(
            r#"{{"tokenizer":"keyword","filter":[{}],"text":"X"}}"#,
            lower(33)
        )),
        400
    );
    let params = |n: usize| {
        (0..n)
            .map(|i| format!(r#""p{i}":1"#))
            .collect::<Vec<_>>()
            .join(",")
    };
    // Over the parameter cap before the type is even read.
    assert_eq!(
        run(format!(
            r#"{{"tokenizer":{{"type":"keyword",{}}},"text":"X"}}"#,
            params(33)
        )),
        400
    );
    let words = |n: usize| vec![r#""a""#; n].join(",");
    assert_eq!(
        run(format!(
            r#"{{"tokenizer":"keyword","filter":[{{"type":"stop","stopwords":[{}]}}],"text":"X"}}"#,
            words(1_024)
        )),
        200
    );
    assert_eq!(
        run(format!(
            r#"{{"tokenizer":"keyword","filter":[{{"type":"stop","stopwords":[{}]}}],"text":"X"}}"#,
            words(1_025)
        )),
        400
    );
    // A null or nested value is the wrong type; a named char filter works.
    assert_eq!(
        run(r#"{"tokenizer":{"type":"keyword","a":null},"text":"x"}"#.into()),
        400
    );
    assert_eq!(
        run(r#"{"tokenizer":{"type":"keyword","a":{}},"text":"x"}"#.into()),
        400
    );
    assert_eq!(
        run(r#"{"tokenizer":"keyword","char_filter":["html_strip"],"text":"<b>x</b>"}"#.into()),
        200
    );
}

// AC-13
#[test]
fn analyze_reads_a_field_and_a_normalizer_of_the_index() {
    let dir = TempDir::new("boot-custom-analyze-field");
    let node = boot(dir.path());
    let create = r#"{
      "settings": {"analysis": {
        "normalizer": {"fold": {"type": "custom", "filter": ["lowercase", "asciifolding"]}},
        "char_filter": {"amp": {"type": "mapping", "mappings": ["& => and"]}},
        "analyzer": {"folding": {"type": "custom", "tokenizer": "whitespace",
            "char_filter": ["amp"], "filter": ["lowercase"]}}
      }},
      "mappings": {"properties": {
        "t": {"type": "text", "analyzer": "folding"},
        "s": {"type": "text"},
        "k": {"type": "keyword"},
        "n": {"type": "keyword", "normalizer": "fold"},
        "i": {"type": "integer"}
      }}
    }"#;
    assert_eq!(call(&node, "PUT", "/f", Some(create)).status, 200);
    let analyze = |body: &str| call(&node, "POST", "/f/_analyze", Some(body));
    let tokens = |body: &str| {
        let r = analyze(body);
        assert_eq!(r.status, 200, "{body}: {}", r.text());
        r.text()
    };
    let t = tokens(r#"{"field":"t","text":"Cafe & Bar"}"#);
    assert!(
        t.contains(r#""token":"and""#) && t.contains(r#""token":"cafe""#),
        "{t}"
    );
    let s = tokens(r#"{"field":"s","text":"Cafe Bar"}"#);
    assert!(s.contains(r#""token":"cafe""#), "{s}");
    let k = tokens(r#"{"field":"k","text":"Cafe Bar"}"#);
    assert!(k.contains(r#""token":"Cafe Bar""#), "{k}");
    let n = tokens(r#"{"field":"n","text":"Café Bar"}"#);
    assert!(n.contains(r#""token":"cafe bar""#), "{n}");
    let n = tokens(r#"{"normalizer":"fold","text":"Café Bar"}"#);
    assert!(n.contains(r#""token":"cafe bar""#), "{n}");
    // The built-in lowercase normalizer needs no definition.
    let l = tokens(r#"{"normalizer":"lowercase","text":"Café BAR"}"#);
    assert!(l.contains(r#""token":"café bar""#), "{l}");
    // `explain` shows a normalizer's stages as an analyzer's, over a keyword tokenizer.
    let e = tokens(r#"{"normalizer":"fold","explain":true,"text":"Café Bar"}"#);
    assert!(
        e.starts_with(r#"{"detail":{"custom_analyzer":true,"charfilters":[],"tokenizer":{"name":"keyword","tokens":[{"token":"Café Bar""#),
        "{e}"
    );
    assert!(
        e.contains(r#"{"name":"asciifolding","tokens":[{"token":"cafe bar""#),
        "{e}"
    );
    // A field reads through its own analyzer or normalizer.
    let e = tokens(r#"{"field":"n","explain":true,"text":"Café Bar"}"#);
    assert!(
        e.contains(r#"{"name":"lowercase","tokens":[{"token":"café bar""#),
        "{e}"
    );
    let e = tokens(r#"{"field":"t","explain":true,"text":"Cafe & Bar"}"#);
    assert!(
        e.contains(r#""charfilters":[{"name":"amp","filtered_text":["Cafe and Bar"]}]"#),
        "{e}"
    );
    // The built-in normalizer is reported as a single named analyzer.
    let detail = tokens(r#"{"normalizer":"lowercase","explain":true,"text":"A"}"#);
    assert!(
        detail.starts_with(r#"{"detail":{"custom_analyzer":false,"analyzer":{"name":"lowercase","tokens":[{"token":"a""#),
        "{detail}"
    );
    // A field the mapping does not hold reads as the standard analyzer.
    let u = tokens(r#"{"field":"nope","text":"Cafe Bar"}"#);
    assert!(u.contains(r#""token":"cafe""#), "{u}");
    for bad in [
        r#"{"field":"i","text":"1"}"#,
        r#"{"normalizer":"missing","text":"a"}"#,
        r#"{"normalizer":"fold","analyzer":"folding","text":"a"}"#,
    ] {
        assert_eq!(analyze(bad).status, 400, "{bad}");
    }
    let r = call(
        &node,
        "POST",
        "/_analyze",
        Some(r#"{"field":"t","text":"a"}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
}

// AC-17
#[test]
fn a_dynamic_template_names_an_analyzer_or_a_normalizer_the_index_defines() {
    let dir = TempDir::new("boot-custom-dynamic-template");
    let node = boot(dir.path());
    let create = r#"{
      "settings": {"analysis": {
        "normalizer": {"fold": {"type": "custom", "filter": ["lowercase", "asciifolding"]}},
        "char_filter": {"amp": {"type": "mapping", "mappings": ["& => and"]}},
        "analyzer": {"folding": {"type": "custom", "tokenizer": "whitespace",
            "char_filter": ["amp"], "filter": ["lowercase"]}}
      }},
      "mappings": {"dynamic_templates": [
        {"texts": {"match": "t_*", "mapping": {"type": "text", "analyzer": "folding"}}},
        {"keys": {"match": "k_*", "mapping": {"type": "keyword", "normalizer": "fold"}}}
      ]}
    }"#;
    let made = call(&node, "PUT", "/d", Some(create));
    assert_eq!(made.status, 200, "{}", made.text());
    let r = call(
        &node,
        "PUT",
        "/d/_doc/1?refresh=true",
        Some(r#"{"t_a":"Cafe & Bar","k_a":"Café Bar"}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let hits = |q: &str| {
        let r = call(
            &node,
            "POST",
            "/d/_search",
            Some(&format!(r#"{{"query":{q}}}"#)),
        );
        assert_eq!(r.status, 200, "{q}: {}", r.text());
        r.text().contains(r#""value":1"#)
    };
    assert!(hits(r#"{"match":{"t_a":"AND"}}"#));
    assert!(hits(r#"{"match_phrase":{"t_a":"cafe and bar"}}"#));
    assert!(hits(r#"{"term":{"k_a":"CAFE BAR"}}"#));
    assert!(!hits(r#"{"term":{"k_a":"other"}}"#));
    // A template naming an analyzer the index does not define is refused at
    // create, not at the first document.
    let bad = r#"{"mappings": {"dynamic_templates": [
        {"x": {"match": "t_*", "mapping": {"type": "text", "analyzer": "nope"}}}]}}"#;
    assert_eq!(call(&node, "PUT", "/e", Some(bad)).status, 400);
    let bad = r#"{"mappings": {"dynamic_templates": [
        {"x": {"match": "k_*", "mapping": {"type": "keyword", "normalizer": "nope"}}}]}}"#;
    assert_eq!(call(&node, "PUT", "/e", Some(bad)).status, 400);
    // Built-ins and a placeholder need no definition.
    let ok = r#"{"mappings": {"dynamic_templates": [
        {"a": {"match": "t_*", "mapping": {"type": "text", "analyzer": "english"}}},
        {"b": {"match": "k_*", "mapping": {"type": "keyword", "normalizer": "lowercase"}}},
        {"c": {"match": "p_*", "mapping": {"type": "text", "analyzer": "{name}"}}}]}}"#;
    assert_eq!(call(&node, "PUT", "/g", Some(ok)).status, 200);
}

// AC-19
#[test]
fn term_vectors_use_the_analyzers_and_normalizers_the_index_defines() {
    let dir = TempDir::new("boot-custom-termvectors");
    let node = boot(dir.path());
    let create = r#"{
      "settings": {"analysis": {
        "normalizer": {"fold": {"type": "custom", "filter": ["lowercase", "asciifolding"]}},
        "char_filter": {"amp": {"type": "mapping", "mappings": ["& => and"]}},
        "analyzer": {"folding": {"type": "custom", "tokenizer": "whitespace",
            "char_filter": ["amp"], "filter": ["lowercase"]}}
      }},
      "mappings": {"properties": {
        "t": {"type": "text", "analyzer": "folding"},
        "s": {"type": "text"},
        "k": {"type": "keyword", "normalizer": "fold"}
      }}
    }"#;
    assert_eq!(call(&node, "PUT", "/v", Some(create)).status, 200);
    let r = call(
        &node,
        "PUT",
        "/v/_doc/1?refresh=true",
        Some(r#"{"t":"Cafe & Bar","s":"Plain Words","k":"Café Bar"}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let r = call(&node, "GET", "/v/_termvectors/1?fields=t,s,k", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let body = r.text();
    assert!(
        body.contains(r#""and""#) && body.contains(r#""cafe""#),
        "{body}"
    );
    assert!(body.contains(r#""plain""#), "{body}");
    assert!(body.contains(r#""cafe bar""#), "{body}");
    // An artificial document is analysed the same way.
    let r = call(
        &node,
        "POST",
        "/v/_termvectors",
        Some(r#"{"doc":{"t":"Tea & Cake"}}"#),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(
        r.text().contains(r#""tea""#) && r.text().contains(r#""and""#),
        "{}",
        r.text()
    );
}

// AC-20
#[test]
fn percolate_matches_through_the_analyzers_an_index_defines() {
    let dir = TempDir::new("boot-custom-percolate");
    let node = boot(dir.path());
    let create = r#"{
      "settings": {"analysis": {
        "char_filter": {"amp": {"type": "mapping", "mappings": ["& => and"]}},
        "analyzer": {"folding": {"type": "custom", "tokenizer": "whitespace",
            "char_filter": ["amp"], "filter": ["lowercase"]}}
      }},
      "mappings": {"properties": {
        "q": {"type": "percolator"},
        "t": {"type": "text", "analyzer": "folding"},
        "s": {"type": "text"}
      }}
    }"#;
    assert_eq!(call(&node, "PUT", "/p", Some(create)).status, 200);
    for (id, query) in [
        ("1", r#"{"match":{"t":"AND"}}"#),
        ("2", r#"{"match":{"s":"plain"}}"#),
        ("3", r#"{"match":{"t":"nothing"}}"#),
    ] {
        let r = call(
            &node,
            "PUT",
            &format!("/p/_doc/{id}?refresh=true"),
            Some(&format!(r#"{{"q":{query}}}"#)),
        );
        assert!(r.status == 200 || r.status == 201, "{}", r.text());
    }
    let ids = |document: &str| -> Vec<String> {
        let body = format!(r#"{{"query":{{"percolate":{{"field":"q","document":{document}}}}}}}"#);
        let r = call(&node, "POST", "/p/_search", Some(&body));
        assert_eq!(r.status, 200, "{}", r.text());
        let text = r.text();
        let mut found: Vec<String> = text
            .match_indices(r#""_id":""#)
            .map(|(at, m)| {
                text[at + m.len()..]
                    .split('"')
                    .next()
                    .unwrap_or_default()
                    .to_owned()
            })
            .collect();
        found.sort();
        found
    };
    // The `&` becomes `and` in the document as it did in the stored query.
    assert_eq!(ids(r#"{"t":"Cafe & Bar"}"#), ["1"]);
    assert_eq!(ids(r#"{"t":"Cafe nothing","s":"plain"}"#), ["2", "3"]);
    assert!(ids(r#"{"t":"Cafe"}"#).is_empty());
    // The stored query highlights the given document through the same analyzer.
    let h = call(
        &node,
        "POST",
        "/p/_search",
        Some(
            r#"{"query":{"percolate":{"field":"q","document":{"t":"Cafe nothing"}}},"highlight":{"fields":{"t":{}}}}"#,
        ),
    );
    assert_eq!(h.status, 200, "{}", h.text());
    assert!(h.text().contains("<em>nothing</em>"), "{}", h.text());
}
