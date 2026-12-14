//! docs/specs/custom-analyzers: a booted node builds the analyzers an index defines in
//! `index.analysis`, and indexes and searches with them.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_KNN" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

const CREATE: &str = r#"{
  "settings": {"analysis": {
    "char_filter": {"amp": {"type": "mapping", "mappings": ["& => and"]}},
    "filter": {"no_the": {"type": "stop", "stopwords": ["the"]}},
    "analyzer": {"folding": {"type": "custom", "tokenizer": "whitespace",
        "char_filter": ["amp"], "filter": ["lowercase", "asciifolding", "no_the"]}}
  }},
  "mappings": {"properties": {"t": {"type": "text", "analyzer": "folding"}, "std": {"type": "text"}}}
}"#;

// AC-1, AC-2, AC-3
#[test]
fn a_defined_analyzer_indexes_and_matches_with_the_same_terms() {
    let dir = TempDir::new("boot-custom-analyzers");
    let node = boot(dir.path());
    let made = call(&node, "PUT", "/a", Some(CREATE));
    assert_eq!(made.status, 200, "{}", made.text());
    let doc = r#"{"t":"The Café & Bar","std":"The Café"}"#;
    let r = call(&node, "PUT", "/a/_doc/1?refresh=true", Some(doc));
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let hits = |q: &str| {
        let r = call(
            &node,
            "POST",
            "/a/_search",
            Some(&format!(r#"{{"query":{q}}}"#)),
        );
        assert_eq!(r.status, 200, "{q}: {}", r.text());
        r.text().contains(r#""value":1"#)
    };
    assert!(hits(r#"{"match":{"t":"CAFE"}}"#));
    assert!(hits(r#"{"match":{"t":"and"}}"#));
    assert!(!hits(r#"{"match":{"t":"the"}}"#));
    assert!(hits(r#"{"match_phrase":{"t":"cafe and bar"}}"#));
    assert!(hits(r#"{"match":{"std":"café"}}"#));
    assert!(!hits(r#"{"match":{"std":"cafe"}}"#));
    // The stored descriptor keeps the stock keys, so the settings read back.
    let s = call(&node, "GET", "/a/_settings", None);
    assert!(s.text().contains("folding"), "{}", s.text());
}

// AC-4
#[test]
fn what_an_index_cannot_build_is_refused_at_create() {
    let dir = TempDir::new("boot-custom-analyzers-refused");
    let node = boot(dir.path());
    let bad = |settings: &str, mapping: &str| {
        let body = format!(r#"{{"settings":{{"analysis":{settings}}},"mappings":{mapping}}}"#);
        call(&node, "PUT", "/b", Some(&body))
    };
    let r = bad(
        r#"{"analyzer":{"a":{"tokenizer":"nope"}}}"#,
        r#"{"properties":{}}"#,
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("nope"), "{}", r.text());
    let r = bad(
        r#"{"analyzer":{"a":{"tokenizer":"standard"}}}"#,
        r#"{"properties":{"t":{"type":"text","analyzer":"missing"}}}"#,
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("has not been configured"), "{}", r.text());
    let r = bad(
        r#"{"analyzer":{"a":{"tokenizer":"standard"}}}"#,
        r#"{"properties":{"t":{"type":"text","analyzer":"a","search_analyzer":"undefined"}}}"#,
    );
    assert_eq!(r.status, 400, "{}", r.text());
}

// AC-5
#[test]
fn analysis_settings_are_final_after_create() {
    let dir = TempDir::new("boot-custom-analyzers-final");
    let node = boot(dir.path());
    assert_eq!(call(&node, "PUT", "/a", Some(CREATE)).status, 200);
    let r = call(
        &node,
        "PUT",
        "/a/_settings",
        Some(r#"{"index.analysis.analyzer.folding.tokenizer":"standard"}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
}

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

// AC-9
#[test]
fn a_search_analyzer_reads_a_query_apart_from_the_index_analyzer() {
    let dir = TempDir::new("boot-custom-search-analyzer");
    let node = boot(dir.path());
    let create = r#"{
      "settings": {"analysis": {
        "filter": {"grams": {"type": "edge_ngram", "min_gram": 2, "max_gram": 5}},
        "analyzer": {"prefixes": {"type": "custom", "tokenizer": "standard", "filter": ["lowercase", "grams"]}}
      }},
      "mappings": {"properties": {
        "t": {"type": "text", "analyzer": "prefixes", "search_analyzer": "standard"},
        "u": {"type": "text", "analyzer": "prefixes"},
        "q": {"type": "text", "analyzer": "prefixes", "search_analyzer": "prefixes",
              "search_quote_analyzer": "standard"}
      }}
    }"#;
    let made = call(&node, "PUT", "/s", Some(create));
    assert_eq!(made.status, 200, "{}", made.text());
    let doc = r#"{"t":"Searching","u":"Searching","q":"Searching"}"#;
    let r = call(&node, "PUT", "/s/_doc/1?refresh=true", Some(doc));
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let hits = |field: &str, text: &str| {
        let q = format!(r#"{{"query":{{"match":{{"{field}":"{text}"}}}}}}"#);
        let r = call(&node, "POST", "/s/_search", Some(&q));
        assert_eq!(r.status, 200, "{}", r.text());
        r.text().contains(r#""value":1"#)
    };
    // The standard search analyzer keeps the query whole: a prefix matches,
    // a longer word than the grams does not.
    assert!(hits("t", "sear"));
    assert!(!hits("t", "searchingly"));
    // Without one the query is cut into grams too, so a long word matches by its head.
    assert!(hits("u", "searchingly"));
    // The same holds for the other queries that analyse text.
    let other = |q: &str| {
        let r = call(
            &node,
            "POST",
            "/s/_search",
            Some(&format!(r#"{{"query":{q}}}"#)),
        );
        assert_eq!(r.status, 200, "{q}: {}", r.text());
        r.text().contains(r#""value":1"#)
    };
    assert!(!other(
        r#"{"multi_match":{"query":"searchingly","fields":["t"]}}"#
    ));
    assert!(!other(
        r#"{"query_string":{"query":"searchingly","default_field":"t"}}"#
    ));
    assert!(other(
        r#"{"query_string":{"query":"sear","default_field":"t"}}"#
    ));
    assert!(other(r#"{"match_phrase":{"t":"sear"}}"#));
    // A phrase is read by the quote analyzer: whole, where a match is cut into grams.
    assert!(other(r#"{"match":{"q":"searchingly"}}"#));
    assert!(!other(r#"{"match_phrase":{"q":"searchingly"}}"#));
    assert!(!other(
        r#"{"query_string":{"query":"\"searchingly\"","default_field":"q"}}"#
    ));
    // What reads the index analyzer or expands terms is refused, not answered
    // from the wrong analyzer.
    let refused = |path: &str, body: &str| {
        let r = call(&node, "POST", path, Some(body));
        assert_eq!(r.status, 400, "{body}: {}", r.text());
    };
    refused(
        "/s/_search",
        r#"{"query":{"match_all":{}},"highlight":{"fields":{"t":{}}}}"#,
    );
    refused("/s/_search", r#"{"query":{"prefix":{"t":"sea"}}}"#);
    refused(
        "/s/_search",
        r#"{"query":{"more_like_this":{"fields":["t"],"like":"searching","min_term_freq":1,"min_doc_freq":1}}}"#,
    );
}

// AC-11
#[test]
fn a_synonym_analyzer_matches_through_its_rules() {
    let dir = TempDir::new("boot-custom-synonyms");
    let node = boot(dir.path());
    let create = r#"{
      "settings": {"analysis": {
        "filter": {"syn": {"type": "synonym", "synonyms": ["quick, fast", "tv => television"]}},
        "analyzer": {"syns": {"type": "custom", "tokenizer": "standard", "filter": ["lowercase", "syn"]}}
      }},
      "mappings": {"properties": {"t": {"type": "text", "analyzer": "syns"}}}
    }"#;
    assert_eq!(call(&node, "PUT", "/y", Some(create)).status, 200);
    let r = call(
        &node,
        "PUT",
        "/y/_doc/1?refresh=true",
        Some(r#"{"t":"A fast TV"}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let hits = |text: &str| {
        let q = format!(r#"{{"query":{{"match":{{"t":"{text}"}}}}}}"#);
        let r = call(&node, "POST", "/y/_search", Some(&q));
        assert_eq!(r.status, 200, "{}", r.text());
        r.text().contains(r#""value":1"#)
    };
    assert!(hits("quick"));
    assert!(hits("television"));
    assert!(hits("tv"));
    assert!(!hits("slow"));
    let bad = r#"{"settings":{"analysis":{
        "filter":{"syn":{"type":"synonym","synonyms":["a, b"],"lenient":"true"}},
        "analyzer":{"s":{"tokenizer":"standard","filter":["syn"]}}}}}"#;
    let r = call(&node, "PUT", "/z", Some(bad));
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("lenient"), "{}", r.text());
}
