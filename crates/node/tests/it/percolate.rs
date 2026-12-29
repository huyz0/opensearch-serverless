//! docs/specs/query-percolate AC-4 and AC-5, end to end: the `percolate`
//! query finds the stored queries that match the given documents, as
//! `PercolateQuery` finds them, over a real writer and reader.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use oss_blob::S3Op;
use serde_json::Value;
use suite_rig::{Cluster, wait_for};

const MAPPING: &str = r#"{"settings":{"index":{"number_of_shards":1}},"mappings":{"properties":{"query":{"type":"percolator"},"msg":{"type":"text"},"tag":{"type":"keyword"},"n":{"type":"long"},"c":{"type":"nested","properties":{"w":{"type":"keyword"}}}}}}"#;

const STORED: &[(&str, &str)] = &[
    ("brown", r#"{"query":{"match":{"msg":"brown"}}}"#),
    (
        "fox_dog",
        r#"{"query":{"match":{"msg":{"query":"fox dog","operator":"and"}}}}"#,
    ),
    ("big", r#"{"query":{"range":{"n":{"gte":10}}}}"#),
    ("red_tag", r#"{"query":{"term":{"tag":"red"}}}"#),
    (
        "child_x",
        r#"{"query":{"nested":{"path":"c","query":{"term":{"c.w":"x"}}}}}"#,
    ),
    // Matches a nested document only, which Java leaves out of the match.
    ("flat_child", r#"{"query":{"term":{"c.w":"x"}}}"#),
    ("plain", r#"{"tag":"not a query"}"#),
];

fn search(cluster: &Cluster, body: &str) -> (u16, Value) {
    let r = cluster.call(0, "POST", "/queries/_search", Some(body));
    (r.status, serde_json::from_str(&r.text()).expect("json"))
}

fn ids(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| h["_id"].as_str().unwrap_or_default().to_owned())
        .collect();
    out.sort();
    out
}

fn percolate(cluster: &Cluster, docs: &str) -> Vec<String> {
    let (status, v) = search(
        cluster,
        &format!(r#"{{"size":20,"query":{{"percolate":{{"field":"query",{docs}}}}}}}"#),
    );
    assert_eq!(status, 200, "{v}");
    ids(&v)
}

#[test]
fn stored_queries_that_match_the_documents_are_found() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let mut body = String::new();
    for (id, doc) in STORED {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"queries\",\"_id\":\"{id}\"}}}}\n{doc}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the stored queries are searchable", 40, || {
        let (status, v) = search(&cluster, r#"{"query":{"match_all":{}}}"#);
        status == 200 && v["hits"]["total"]["value"] == STORED.len()
    });

    assert_eq!(
        percolate(
            &cluster,
            r#""document":{"msg":"the quick brown fox","n":3}"#
        ),
        ["brown"]
    );
    assert_eq!(
        percolate(
            &cluster,
            r#""document":{"msg":"a fox and a dog","n":12,"tag":"red"}"#
        ),
        ["big", "fox_dog", "red_tag"]
    );
    // Any of several documents.
    assert_eq!(
        percolate(&cluster, r#""documents":[{"msg":"brown"},{"tag":"red"}]"#),
        ["brown", "red_tag"]
    );
    // A nested object matches a query over it, and never a root query by itself.
    assert_eq!(
        percolate(&cluster, r#""document":{"c":[{"w":"y"},{"w":"x"}]}"#),
        ["child_x"]
    );
    assert!(percolate(&cluster, r#""document":{"msg":"nothing here"}"#).is_empty());

    // Composes with another query, and scores as the stored query scores.
    let (status, v) = search(
        &cluster,
        r#"{"query":{"bool":{"must":{"percolate":{"field":"query","document":{"msg":"brown fox dog"},"boost":2}},"filter":{"ids":{"values":["brown","fox_dog"]}}}}}"#,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(ids(&v), ["brown", "fox_dog"]);
    let score = |v: &Value, id: &str| {
        v["hits"]["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .find(|h| h["_id"] == id)
            .and_then(|h| h["_score"].as_f64())
            .expect("scored")
    };
    let (_, once) = search(
        &cluster,
        r#"{"query":{"percolate":{"field":"query","document":{"msg":"brown fox dog"}}}}"#,
    );
    for id in ["brown", "fox_dog"] {
        assert!(score(&once, id) > 0.0, "{once}");
        assert!(
            (score(&v, id) - 2.0 * score(&once, id)).abs() < 1e-5,
            "{v} {once}"
        );
    }
    // BM25 over the one document, as `MemoryIndex` scores it: idf
    // ln(1 + 0.5 / 1.5) times 1 / (1 + 1.2).
    let bm25 = (4.0_f64 / 3.0).ln() / 2.2;
    assert!((score(&once, "brown") - bm25).abs() < 1e-5, "{once}");
    // In a filter context the match alone counts.
    let (status, v) = search(
        &cluster,
        r#"{"query":{"constant_score":{"filter":{"percolate":{"field":"query","document":{"msg":"brown"}}},"boost":3}}}"#,
    );
    assert_eq!(status, 200, "{v}");
    assert_eq!(ids(&v), ["brown"]);
    assert!((score(&v, "brown") - 3.0).abs() < 1e-6, "{v}");
    // Two words score above one, as the stored query scores the document.
    assert!(score(&once, "fox_dog") > score(&once, "brown"), "{once}");

    // A deleted stored query is not found.
    let gone = cluster.call(0, "DELETE", "/queries/_doc/red_tag?refresh=true", None);
    assert_eq!(gone.status, 200, "{}", gone.text());
    wait_for("the delete is seen", 40, || {
        percolate(&cluster, r#""document":{"tag":"red"}"#).is_empty()
    });

    // `doToQuery`'s refusals.
    let refused = |field: &str| {
        let (status, v) = search(
            &cluster,
            &format!(r#"{{"query":{{"percolate":{{"field":"{field}","document":{{}}}}}}}}"#),
        );
        assert_eq!(status, 400, "{v}");
        v.to_string()
    };
    assert!(refused("nope").contains("field [nope] does not exist"));
    // `doToQuery` refuses an empty list before it looks at the field.
    let (status, v) = search(
        &cluster,
        r#"{"query":{"percolate":{"field":"nope","documents":[]}}}"#,
    );
    assert_ne!(status, 200, "{v}");
    assert!(v.to_string().contains("no document to percolate"), "{v}");
    // `_explain` refuses the query before reading any stored query.
    let r = cluster.call(
        0,
        "POST",
        "/queries/_explain/brown",
        Some(r#"{"query":{"percolate":{"field":"query","document":{"msg":"brown"}}}}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(
        r.text().contains("explain of a percolate query"),
        "{}",
        r.text()
    );
    assert!(
        refused("tag")
            .contains("expected field [tag] to be of type [percolator], but is of type [keyword]")
    );
}

#[test]
fn stored_queries_are_read_in_one_batch_of_chunks() {
    const QUERIES: usize = 400;
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    // Incompressible padding spreads the stored queries over many chunks of
    // stored fields.
    let mut body = String::new();
    let mut seed = 0x9e37_79b9_u32;
    for id in 0..QUERIES {
        let pad: String = (0..8_000)
            .map(|_| {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                char::from(b'a' + u8::try_from(seed % 26).expect("letter"))
            })
            .collect();
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"queries\",\"_id\":\"q{id}\"}}}}\n{{\"query\":{{\"term\":{{\"tag\":\"t{id}\"}}}},\"pad\":\"{pad}\"}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    // Counted without reading a stored field.
    wait_for("the stored queries are searchable", 40, || {
        let (status, v) = search(&cluster, r#"{"size":0,"query":{"match_all":{}}}"#);
        status == 200 && v["hits"]["total"]["value"] == QUERIES
    });
    let before = cluster.sent(S3Op::GetRange);
    assert_eq!(percolate(&cluster, r#""document":{"tag":"t7"}"#), ["q7"]);
    let reads = cluster.sent(S3Op::GetRange) - before;
    assert!(
        reads <= 2,
        "{reads} ranged reads for {QUERIES} stored queries"
    );
}

// docs/specs/query-percolate-extract AC-6.
#[test]
fn a_stored_query_whose_terms_the_documents_lack_is_not_verified() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let red = r#"{"query":{"term":{"tag":"red"}}}"#;
    let r = cluster.call(0, "PUT", "/queries/_doc/red?refresh=true", Some(red));
    assert_eq!(r.status, 201, "{}", r.text());
    // A segment of its own, whose stored fields are a mebibyte that does not
    // compress: verifying its query would read them.
    let mut seed = 0x2545_f491_u32;
    let pad: String = (0..1 << 20)
        .map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            char::from(b'a' + u8::try_from(seed % 26).expect("letter"))
        })
        .collect();
    let blue = format!(r#"{{"query":{{"term":{{"tag":"blue"}}}},"pad":"{pad}"}}"#);
    let r = cluster.call(0, "PUT", "/queries/_doc/blue?refresh=true", Some(&blue));
    assert_eq!(r.status, 201, "{}", r.text());
    wait_for("the stored queries are searchable", 40, || {
        let (status, v) = search(&cluster, r#"{"size":0,"query":{"match_all":{}}}"#);
        status == 200 && v["hits"]["total"]["value"] == 2
    });
    // The writing node, whose cache holds every page it wrote, stops; the
    // node that takes the shard over opens its segments cold.
    let cold = cluster.add("n2");
    wait_for("the reader sees both nodes", 30, || {
        cluster.nodes_seen(cold) == 2
    });
    cluster.kill(0);
    wait_for(
        "the shard is served again, counted without a stored field",
        60,
        || {
            let r = cluster.call(
                cold,
                "POST",
                "/queries/_search",
                Some(r#"{"size":0,"query":{"match_all":{}}}"#),
            );
            r.status == 200 && r.text().contains(r#""value":2"#)
        },
    );
    let on_cold = |tag: &str| {
        let body = format!(
            r#"{{"query":{{"percolate":{{"field":"query","document":{{"tag":"{tag}"}}}}}}}}"#
        );
        let r = cluster.call(cold, "POST", "/queries/_search", Some(&body));
        assert_eq!(r.status, 200, "{}", r.text());
        ids(&serde_json::from_str(&r.text()).expect("json"))
    };
    let before = cluster.sent_total();
    assert_eq!(on_cold("red"), ["red"]);
    let after = cluster.sent_total();
    // The open read every file of a page or less, so the percolate reads
    // nothing; verifying the padded query would read its page of half a
    // mebibyte.
    let sent = (after.0 - before.0, after.1 - before.1);
    assert_eq!(
        sent,
        (0, 0),
        "requests and bytes: the padded query was verified"
    );
    // The matches, by hand: each stored query matches its own tag.
    assert_eq!(on_cold("blue"), ["blue"]);
    assert!(on_cold("green").is_empty());
}

// docs/specs/query-percolate-extract AC-5 and AC-6: what the writer extracts
// narrows without losing a match, a minimum of two and a partial result
// among them.
#[test]
fn narrowed_stored_queries_lose_no_match() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let stored = [
        // Complete, minimum 2.
        (
            "both",
            r#"{"query":{"bool":{"must":[{"term":{"tag":"a"}},{"term":{"tag":"b"}}]}}}"#,
        ),
        // Partial: a candidate by its terms, then verified.
        (
            "phrase",
            r#"{"query":{"match_phrase":{"msg":"quick fox"}}}"#,
        ),
        // Failed and complete.
        ("all", r#"{"query":{"match_all":{}}}"#),
        // Unknown: failed alone.
        ("big", r#"{"query":{"range":{"n":{"gte":10}}}}"#),
    ];
    let mut body = String::new();
    for (id, doc) in stored {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"queries\",\"_id\":\"{id}\"}}}}\n{doc}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the stored queries are searchable", 40, || {
        let (status, v) = search(&cluster, r#"{"size":0,"query":{"match_all":{}}}"#);
        status == 200 && v["hits"]["total"]["value"] == stored.len()
    });
    for (doc, want) in [
        (r#"{"tag":"a"}"#, vec!["all"]),
        (r#"{"tag":["a","b"]}"#, vec!["all", "both"]),
        (r#"{"msg":"fox quick","n":3}"#, vec!["all"]),
        (
            r#"{"msg":"the quick fox","n":12}"#,
            vec!["all", "big", "phrase"],
        ),
    ] {
        assert_eq!(
            percolate(&cluster, &format!(r#""document":{doc}"#)),
            want,
            "{doc}"
        );
    }
}

/// The ids a search of `query` finds, and the score of each.
fn hits_of(cluster: &Cluster, query: &str) -> Vec<(String, f64)> {
    let (status, v) = search(cluster, &format!(r#"{{"size":20,"query":{query}}}"#));
    assert_eq!(status, 200, "{v}");
    let mut out: Vec<(String, f64)> = v["hits"]["hits"]
        .as_array()
        .expect("hits")
        .iter()
        .map(|h| {
            (
                h["_id"].as_str().unwrap_or_default().to_owned(),
                h["_score"].as_f64().unwrap_or(f64::NAN),
            )
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// docs/specs/query-percolate-shortcut AC-1 and AC-2: a percolate whose
/// scores are dropped finds what a scored one finds, for one document and
/// for those the shortcut must verify (two documents, a nested object).
#[test]
fn an_unscored_percolate_finds_what_a_scored_one_finds() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    let made = cluster.call(0, "PUT", "/queries", Some(MAPPING));
    assert_eq!(made.status, 200, "{}", made.text());
    let stored = [
        ("a", r#"{"query":{"term":{"tag":"a"}}}"#),
        (
            "both",
            r#"{"query":{"bool":{"must":[{"term":{"tag":"a"}},{"term":{"tag":"b"}}]}}}"#,
        ),
        (
            "phrase",
            r#"{"query":{"match_phrase":{"msg":"quick fox"}}}"#,
        ),
        ("all", r#"{"query":{"match_all":{}}}"#),
        ("big", r#"{"query":{"range":{"n":{"gte":10}}}}"#),
        ("flat_child", r#"{"query":{"term":{"c.w":"x"}}}"#),
    ];
    let mut body = String::new();
    for (id, doc) in stored {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"queries\",\"_id\":\"{id}\"}}}}\n{doc}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    wait_for("the stored queries are searchable", 40, || {
        let (status, v) = search(&cluster, r#"{"size":0,"query":{"match_all":{}}}"#);
        status == 200 && v["hits"]["total"]["value"] == stored.len()
    });
    let all: Vec<&str> = {
        let mut ids: Vec<&str> = stored.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        ids
    };
    for (docs, want) in [
        (r#""document":{"tag":"a"}"#, vec!["a", "all"]),
        (r#""document":{"tag":["a","b"]}"#, vec!["a", "all", "both"]),
        (
            r#""document":{"msg":"the quick fox","n":12}"#,
            vec!["all", "big", "phrase"],
        ),
        // Each document holds one of `both`'s terms: a candidate, no match.
        (r#""documents":[{"tag":"a"},{"tag":"b"}]"#, vec!["a", "all"]),
        // `c.w` is a nested document's: a candidate, no match of the root.
        (r#""document":{"c":[{"w":"x"}]}"#, vec!["all"]),
    ] {
        let p = format!(r#"{{"percolate":{{"field":"query",{docs}}}}}"#);
        let scored = hits_of(&cluster, &format!(r#"{{"bool":{{"must":[{p}]}}}}"#));
        let names: Vec<&str> = scored.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(names, want, "{docs}");
        assert!(
            scored.iter().all(|(_, s)| *s > 0.0),
            "a scored match has a score: {scored:?}"
        );
        let unscored = |query: String| -> Vec<String> {
            hits_of(&cluster, &query)
                .into_iter()
                .map(|(id, _)| id)
                .collect()
        };
        assert_eq!(
            unscored(format!(r#"{{"bool":{{"filter":[{p}]}}}}"#)),
            want,
            "filter {docs}"
        );
        assert_eq!(
            unscored(format!(r#"{{"constant_score":{{"filter":{p}}}}}"#)),
            want,
            "constant_score {docs}"
        );
        // A named query scored on its own (`include_named_queries_score`)
        // verifies, and gives the scored percolate's scores.
        let r = cluster.call(
            0,
            "POST",
            "/queries/_search?include_named_queries_score=true",
            Some(&format!(
                r#"{{"size":20,"query":{{"bool":{{"filter":[{{"bool":{{"must":[{p}],"_name":"n"}}}}]}}}}}}"#
            )),
        );
        assert_eq!(r.status, 200, "{}", r.text());
        let v: Value = serde_json::from_str(&r.text()).expect("json");
        let mut named: Vec<(String, f64)> = v["hits"]["hits"]
            .as_array()
            .expect("hits")
            .iter()
            .map(|h| {
                (
                    h["_id"].as_str().unwrap_or_default().to_owned(),
                    h["matched_queries"]["n"].as_f64().unwrap_or(f64::NAN),
                )
            })
            .collect();
        named.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(named, scored, "named scores {docs}");
        let rest: Vec<&str> = all
            .iter()
            .copied()
            .filter(|id| !want.contains(id))
            .collect();
        assert_eq!(
            unscored(format!(
                r#"{{"bool":{{"must":[{{"match_all":{{}}}}],"must_not":[{p}]}}}}"#
            )),
            rest,
            "must_not {docs}"
        );
    }
}
