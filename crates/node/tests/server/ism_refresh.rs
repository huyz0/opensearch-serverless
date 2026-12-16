//! docs/specs/ism-refresh-analyzers: the refresh of search analyzers, with
//! the shapes of the stock recording (`fixtures/stock-plugins/ism-refresh.json`).

use crate::ism_rig::{BUF, Rig, call, json, rig, seed};

use std::sync::Arc;

use oss_blob::BlobStore;
use oss_format::{AliasRecord, IndexRecord};
use oss_meta::{DeleteMode, DescriptorStore};
use serde_json::{Value, json};

const REFRESH: &str = "/_plugins/_refresh_search_analyzers";

fn three_shards(r: &Rig) {
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let descriptors =
        DescriptorStore::new(blobs, "", DeleteMode::Conditional).expect("descriptors");
    let record = IndexRecord::new("ra-s3", "uuid-ra-s3", 3);
    descriptors
        .create(&record, 1, &mut vec![0u8; BUF])
        .expect("index");
    descriptors
        .create_alias(
            &AliasRecord::new("ra-both", &["ra-s1", "ra-s3"]),
            1,
            &mut vec![0u8; BUF],
        )
        .expect("alias");
}

fn indices(answer: &Value) -> Vec<String> {
    let mut names: Vec<String> = answer["successful_refresh_details"]
        .as_array()
        .expect("details")
        .iter()
        .map(|d| {
            assert_eq!(d["refreshed_analyzers"], json!([]), "{answer}");
            d["index"].as_str().expect("index").to_owned()
        })
        .collect();
    names.sort();
    names
}

// AC-1
#[test]
fn refresh_answers_the_plugins_shape_with_primary_shard_counts_and_alias_members() {
    let r = rig();
    seed(&r, "ra-s1", 1);
    three_shards(&r);
    let one = json(&call(&r, "POST", &format!("{REFRESH}/ra-s1"), None));
    assert_eq!(
        one["_shards"],
        json!({"total": 1, "successful": 1, "failed": 0})
    );
    assert_eq!(indices(&one), ["ra-s1"]);
    let both = json(&call(&r, "POST", &format!("{REFRESH}/ra-s1,ra-s3"), None));
    assert_eq!(
        both["_shards"],
        json!({"total": 4, "successful": 4, "failed": 0})
    );
    assert_eq!(indices(&both), ["ra-s1", "ra-s3"]);
    let wide = json(&call(&r, "POST", &format!("{REFRESH}/ra-both,ra-s1"), None));
    assert_eq!(wide["_shards"]["total"], 4, "{wide}");
    assert_eq!(indices(&wide), ["ra-s1", "ra-s3"]);
    let legacy = call(
        &r,
        "POST",
        "/_opendistro/_refresh_search_analyzers/ra-s1",
        None,
    );
    assert_eq!(legacy.status, 200, "{}", legacy.text());
    assert_eq!(json(&legacy)["_shards"]["total"], 1);
}

// AC-2
#[test]
fn refresh_refuses_a_missing_index_and_no_index_like_the_plugin() {
    let r = rig();
    seed(&r, "ra-s1", 1);
    for target in ["ra-nope", "ra-s1,ra-nope"] {
        let missing = call(&r, "POST", &format!("{REFRESH}/{target}"), None);
        assert_eq!(missing.status, 404, "{}", missing.text());
        let body = json(&missing);
        assert_eq!(body["error"]["type"], "index_not_found_exception");
        assert_eq!(body["error"]["reason"], "no such index [ra-nope]");
    }
    let none = call(&r, "POST", REFRESH, None);
    assert_eq!(none.status, 400, "{}", none.text());
    assert_eq!(json(&none)["error"]["reason"], "Missing indices");
    let legacy = call(&r, "POST", "/_opendistro/_refresh_search_analyzers", None);
    assert_eq!(legacy.status, 400, "{}", legacy.text());
}

// AC-3
#[test]
fn refresh_refuses_a_wildcard_and_all() {
    let r = rig();
    seed(&r, "ra-s1", 1);
    for target in ["ra-*", "_all"] {
        let refused = call(&r, "POST", &format!("{REFRESH}/{target}"), None);
        assert_eq!(refused.status, 400, "{}", refused.text());
    }
}
