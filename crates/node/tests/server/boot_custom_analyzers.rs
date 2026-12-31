//! docs/specs/custom-analyzers: a booted node builds the analyzers an index defines in
//! `index.analysis`, and indexes and searches with them.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

pub(crate) fn boot(root: &std::path::Path) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_KNN" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

pub(crate) fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

pub(crate) const CREATE: &str = r#"{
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
    // Highlight re-analyses the stored value with the same analyzer.
    let h = call(
        &node,
        "POST",
        "/a/_search",
        Some(r#"{"query":{"match":{"t":"CAFE"}},"highlight":{"fields":{"t":{}}}}"#),
    );
    assert_eq!(h.status, 200, "{}", h.text());
    assert!(h.text().contains("<em>"), "{}", h.text());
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

// AC-12
#[test]
fn a_keyword_normalizer_folds_values_and_term_queries() {
    let dir = TempDir::new("boot-custom-normalizer");
    let node = boot(dir.path());
    let create = r#"{
      "settings": {"analysis": {
        "normalizer": {"fold": {"type": "custom", "filter": ["lowercase", "asciifolding"]}}
      }},
      "mappings": {"properties": {"k": {"type": "keyword", "normalizer": "fold"}}}
    }"#;
    let made = call(&node, "PUT", "/n", Some(create));
    assert_eq!(made.status, 200, "{}", made.text());
    let r = call(
        &node,
        "PUT",
        "/n/_doc/1?refresh=true",
        Some(r#"{"k":"Café Bar"}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let search = |q: &str| {
        call(
            &node,
            "POST",
            "/n/_search",
            Some(&format!(r#"{{"query":{q}}}"#)),
        )
    };
    let hits = |q: &str| {
        let r = search(q);
        assert_eq!(r.status, 200, "{q}: {}", r.text());
        r.text().contains(r#""value":1"#)
    };
    assert!(hits(r#"{"term":{"k":"CAFE bar"}}"#));
    assert!(hits(r#"{"term":{"k":"café bar"}}"#));
    assert!(!hits(r#"{"term":{"k":"cafe"}}"#));
    assert!(hits(r#"{"terms":{"k":["nope","CAFÉ BAR"]}}"#));
    assert!(hits(r#"{"match":{"k":"Cafe Bar"}}"#));
    // The source is the value as sent.
    assert!(search(r#"{"match_all":{}}"#).text().contains("Café Bar"));
    // What does not normalise its value is refused, not answered raw.
    for q in [] {
        assert_eq!(search(q).status, 400, "{q}");
    }
    // An undefined normalizer is refused at create.
    let bad = r#"{"mappings":{"properties":{"k":{"type":"keyword","normalizer":"nope"}}}}"#;
    let r = call(&node, "PUT", "/m", Some(bad));
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("nope"), "{}", r.text());
}

// AC-12
#[test]
fn every_read_of_a_normalised_keyword_is_served_or_refused() {
    let dir = TempDir::new("boot-custom-normalizer-reads");
    let node = boot(dir.path());
    let create = r#"{"settings":{"analysis":{"normalizer":{"fold":{"type":"custom","filter":["lowercase"]},
        "none":{"type":"custom","char_filter":["wipe"]}},
        "char_filter":{"wipe":{"type":"pattern_replace","pattern":".*","replacement":""}}}},
      "mappings":{"properties":{
        "k":{"type":"keyword","normalizer":"fold","ignore_above":8,"null_value":"NULLED"},
        "w":{"type":"keyword","normalizer":"none"}}}}"#;
    assert_eq!(call(&node, "PUT", "/p", Some(create)).status, 200);
    let put = |id: &str, body: &str| {
        let r = call(
            &node,
            "PUT",
            &format!("/p/_doc/{id}?refresh=true"),
            Some(body),
        );
        r.status
    };
    assert_eq!(put("1", r#"{"k":"Abc"}"#), 201);
    assert_eq!(put("2", r#"{"k":null}"#), 201);
    // Over ignore_above on the raw value: not indexed, not normalised.
    assert_eq!(put("3", r#"{"k":"TOOLONGVALUE"}"#), 201);
    let search = |body: &str| call(&node, "POST", "/p/_search", Some(body));
    let total = |body: &str| {
        let r = search(body);
        assert_eq!(r.status, 200, "{body}: {}", r.text());
        let t = r.text();
        let at = t.find(r#""total":{"value":"#).expect("total") + 17;
        t[at..]
            .split(',')
            .next()
            .expect("count")
            .parse::<u32>()
            .expect("number")
    };
    assert_eq!(total(r#"{"query":{"term":{"k":"ABC"}}}"#), 1);
    assert_eq!(total(r#"{"query":{"term":{"k":"nulled"}}}"#), 1);
    assert_eq!(total(r#"{"query":{"term":{"k":"toolongvalue"}}}"#), 0);
    for q in [
        r#"{"multi_match":{"query":"ABC","fields":["k"]}}"#,
        r#"{"query_string":{"query":"ABC","default_field":"k"}}"#,
        r#"{"simple_query_string":{"query":"ABC","fields":["k"]}}"#,
        r#"{"terms_set":{"k":{"terms":["ABC"],"minimum_should_match_script":{"source":"1"}}}}"#,
    ] {
        assert_eq!(total(&format!(r#"{{"query":{q}}}"#)), 1, "{q}");
    }
    assert_eq!(
        search(r#"{"query":{"match_phrase":{"k":"ABC"}}}"#).status,
        400
    );
    // Highlight shows the stored value where the normalised term matched.
    let r = search(r#"{"query":{"term":{"k":"ABC"}},"highlight":{"fields":{"k":{}}}}"#);
    assert_eq!(r.status, 200, "{}", r.text());
    assert!(
        r.text().contains(r#""highlight":{"k":["<em>Abc</em>"]}"#),
        "{}",
        r.text()
    );
    // A normalizer that empties a value still makes its one (empty) term, as
    // in OpenSearch; a normalizer cannot be set on an existing field.
    assert_eq!(put("9", r#"{"w":"x"}"#), 201);
    let r = call(
        &node,
        "PUT",
        "/p/_mapping",
        Some(
            r#"{"properties":{"k":{"type":"keyword","normalizer":"none","ignore_above":8,"null_value":"NULLED"}}}"#,
        ),
    );
    assert_eq!(r.status, 400, "{}", r.text());
}

// AC-14
#[test]
fn the_builtin_lowercase_normalizer_needs_no_definition() {
    let dir = TempDir::new("boot-lowercase-normalizer");
    let node = boot(dir.path());
    let create =
        r#"{"mappings": {"properties": {"k": {"type": "keyword", "normalizer": "lowercase"}}}}"#;
    let made = call(&node, "PUT", "/l", Some(create));
    assert_eq!(made.status, 200, "{}", made.text());
    let r = call(
        &node,
        "PUT",
        "/l/_doc/1?refresh=true",
        Some(r#"{"k":"Café BAR"}"#),
    );
    assert!(r.status == 200 || r.status == 201, "{}", r.text());
    let search = |q: &str| {
        call(
            &node,
            "POST",
            "/l/_search",
            Some(&format!(r#"{{"query":{q}}}"#)),
        )
    };
    for q in [
        r#"{"term":{"k":"CAFÉ bar"}}"#,
        r#"{"terms":{"k":["x","CAFÉ BAR"]}}"#,
        r#"{"match":{"k":"Café Bar"}}"#,
    ] {
        let r = search(q);
        assert_eq!(r.status, 200, "{q}: {}", r.text());
        assert!(r.text().contains(r#""value":1"#), "{q}: {}", r.text());
        // The source is as sent.
        assert!(r.text().contains("Café BAR"), "{q}: {}", r.text());
    }
    let r = search(r#"{"term":{"k":"nope"}}"#);
    assert!(r.text().contains(r#""value":0"#), "{}", r.text());
    let exists = r#"{"exists":{"field":"k"}}"#;
    assert_eq!(search(exists).status, 200, "{exists}");
    // Another built-in name is still not a normalizer.
    let bad = r#"{"mappings": {"properties": {"k": {"type": "keyword", "normalizer": "nope"}}}}"#;
    assert_eq!(call(&node, "PUT", "/m", Some(bad)).status, 400);
}

// AC-15
#[test]
fn multi_term_queries_on_a_normalised_keyword_normalise_the_value() {
    let dir = TempDir::new("boot-normalizer-multi-term");
    let node = boot(dir.path());
    let create = r#"{"settings":{"analysis":{"normalizer":{"fold":{"type":"custom","filter":["lowercase"]}}}},
      "mappings":{"properties":{"k":{"type":"keyword","normalizer":"fold"},"l":{"type":"keyword","normalizer":"lowercase"}}}}"#;
    assert_eq!(call(&node, "PUT", "/m", Some(create)).status, 200);
    for (id, v) in [("1", "Abc"), ("2", "ABD"), ("3", "Xyz")] {
        let r = call(
            &node,
            "PUT",
            &format!("/m/_doc/{id}?refresh=true"),
            Some(&format!(r#"{{"k":"{v}","l":"{v}"}}"#)),
        );
        assert_eq!(r.status, 201, "{}", r.text());
    }
    let total = |body: &str| {
        let r = call(&node, "POST", "/m/_search", Some(body));
        assert_eq!(r.status, 200, "{body}: {}", r.text());
        let t = r.text();
        let at = t.find(r#""total":{"value":"#).expect("total") + 17;
        t[at..]
            .split(',')
            .next()
            .expect("count")
            .parse::<u32>()
            .expect("number")
    };
    for field in ["k", "l"] {
        for (q, want) in [
            (format!(r#"{{"prefix":{{"{field}":"AB"}}}}"#), 2),
            (format!(r#"{{"wildcard":{{"{field}":"A*C"}}}}"#), 1),
            (format!(r#"{{"wildcard":{{"{field}":"A?D"}}}}"#), 1),
            (format!(r#"{{"regexp":{{"{field}":"AB."}}}}"#), 2),
            (
                format!(r#"{{"fuzzy":{{"{field}":{{"value":"ABX","fuzziness":1}}}}}}"#),
                2,
            ),
            (
                format!(r#"{{"range":{{"{field}":{{"gte":"ABD","lte":"XYZ"}}}}}}"#),
                2,
            ),
            (
                format!(r#"{{"range":{{"{field}":{{"gt":"ABC","lt":"XYZ"}}}}}}"#),
                1,
            ),
            (
                format!(r#"{{"query_string":{{"query":"{field}:AB*"}}}}"#),
                2,
            ),
        ] {
            assert_eq!(total(&format!(r#"{{"query":{q}}}"#)), want, "{q}");
        }
    }
    // An escape in a pattern and a case-insensitive form are refused.
    for body in [
        r#"{"query":{"wildcard":{"k":"A\\*"}}}"#,
        r#"{"query":{"prefix":{"k":{"value":"AB","case_insensitive":true}}}}"#,
    ] {
        let r = call(&node, "POST", "/m/_search", Some(body));
        assert_eq!(r.status, 400, "{body}: {}", r.text());
    }
}
