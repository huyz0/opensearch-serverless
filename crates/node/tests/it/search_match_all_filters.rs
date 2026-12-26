//! Filters that each match every document filter nothing, however many there are and whatever they are wrapped in.

use serde_json::{Value, json};

use crate::support::{request, start};

fn ask(api: &str, body: &Value) -> Value {
    let node = start();
    let path = format!("/compat-paging-sort/{api}");
    let r = request(
        node.addr(),
        "POST",
        &path,
        Some(body.to_string().as_bytes()),
    );
    let text = r.text();
    assert_eq!(r.status, 200, "{text}");
    serde_json::from_str(&text).expect("json")
}

#[test]
fn filters_that_match_everything_filter_nothing() {
    let all = json!({"match_all": {}});
    let every = ask("_search", &json!({"query": all, "track_total_hits": true}));
    let every = every["hits"]["total"]["value"].as_u64().expect("total");
    let animal = json!({"term": {"tag": "animal"}});
    let but_animals = json!({"query": {"bool": {"must_not": [animal]}}});
    let but_animals = ask("_count", &but_animals)["count"]
        .as_u64()
        .expect("count");
    assert!(but_animals > 0 && but_animals < every);

    let in_bool = json!({"bool": {"filter": [all]}});
    let constant = json!({"constant_score": {"filter": all}});
    let mut wrong = Vec::new();
    for filters in [
        json!([all]),
        json!([all, all]),
        json!([all, all, all]),
        json!([in_bool, in_bool]),
        json!([in_bool, all]),
        json!([constant, constant]),
        json!([constant, in_bool]),
        json!([{"bool": {"filter": [all, all]}}, all]),
    ] {
        for (more, want) in [
            (json!({}), every),
            (json!({"should": [animal]}), every),
            (json!({"must_not": [animal]}), but_animals),
        ] {
            let mut query = more;
            query["filter"] = filters.clone();
            let query = json!({"bool": query});
            let found = ask(
                "_search",
                &json!({"query": query, "track_total_hits": true}),
            );
            let total = found["hits"]["total"]["value"].as_u64();
            let count = ask("_count", &json!({"query": query}))["count"].as_u64();
            let body = json!({"size": 0, "aggs": {"a": {"filter": query}}});
            let bucket = ask("_search", &body)["aggregations"]["a"]["doc_count"].as_u64();
            if [total, count, bucket] != [Some(want); 3] {
                wrong.push(format!(
                    "{query}: {total:?} {count:?} {bucket:?}, not {want}"
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
