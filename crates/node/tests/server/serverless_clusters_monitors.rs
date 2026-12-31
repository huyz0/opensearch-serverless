//! docs/specs/serverless-clusters, stored reads of another cluster's index:
//! a monitor whose inputs, or a model whose training, read an index another
//! serverless cluster holds is refused when it is made.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;
use serde_json::json;

use crate::serverless_clusters_forward::{boot, map, send};

const ELSEWHERE: &str = "the request names indices that another serverless cluster holds";
const MONITORS: &str = "/_plugins/_alerting/monitors";

fn expect(reply: (u16, String), status: u16) -> String {
    assert_eq!(reply.0, status, "{}", reply.1);
    reply.1
}

fn refused(reply: (u16, String)) {
    let text = expect(reply, 400);
    assert!(text.contains(ELSEWHERE), "{text}");
}

fn monitor(indices: &[&str]) -> String {
    json!({
        "type": "monitor", "name": "m", "monitor_type": "query_level_monitor",
        "enabled": false,
        "schedule": {"period": {"interval": 5, "unit": "MINUTES"}},
        "inputs": [{"search": {"indices": indices, "query": {"size": 0, "query": {"match_all": {}}}}}],
        "triggers": []
    })
    .to_string()
}

// AC-23
#[test]
fn a_monitor_or_model_reading_another_clusters_index_is_refused() {
    let (dir_a, dir_b) = (TempDir::new("monitors-a"), TempDir::new("monitors-b"));
    let (a, b) = (boot(dir_a.path(), "na"), boot(dir_b.path(), "nb"));
    let origins = format!("a=http://{},b=http://{}", a.addr(), b.addr());
    // tenant-42 -> 3554 (a), globex -> 12846 (b).
    let slots = "1;_;0-8000=a;8001-16383=b";
    for index in ["tenant-42_x", "globex_x"] {
        let path = format!("/{index}/_doc/1?refresh=true");
        expect(send(&a, "PUT", &path, Some(r#"{"n":1}"#)), 201);
    }
    // A monitor stored before the map placed its index elsewhere.
    let (status, text) = send(&a, "POST", MONITORS, Some(&monitor(&["globex_x"])));
    assert_eq!(status, 201, "{text}");
    let early: serde_json::Value = serde_json::from_str(&text).expect("json");
    let early = early["_id"].as_str().expect("id").to_owned();
    map(&a, "a", &origins, slots);
    map(&b, "b", &origins, slots);
    // Run or put again, it is refused.
    refused(send(
        &a,
        "POST",
        &format!("{MONITORS}/{early}/_execute"),
        None,
    ));
    let again = monitor(&["globex_x"]);
    refused(send(
        &a,
        "PUT",
        &format!("{MONITORS}/{early}"),
        Some(&again),
    ));
    // A monitor over this cluster's index is made here; a pattern is not
    // placed, and is judged here as before.
    let made = send(&a, "POST", MONITORS, Some(&monitor(&["tenant-42_x"])));
    expect(made, 201);
    let (status, text) = send(&a, "POST", MONITORS, Some(&monitor(&["globex*"])));
    assert!(!text.contains(ELSEWHERE), "{status} {text}");
    assert_eq!(status, 201, "{text}");
    // One reading another cluster's index is refused, as is its dry run.
    refused(send(&a, "POST", MONITORS, Some(&monitor(&["globex_x"]))));
    let both = monitor(&["tenant-42_x", "globex_x"]);
    refused(send(&a, "POST", MONITORS, Some(&both)));
    let run = format!("{MONITORS}/_execute");
    refused(send(&a, "POST", &run, Some(&monitor(&["globex_x"]))));
    // A document-level monitor's indices are placed the same way.
    let mut docs: serde_json::Value = serde_json::from_str(&monitor(&[])).expect("json");
    docs["monitor_type"] = json!("doc_level_monitor");
    docs["inputs"] = json!([{"doc_level_input": {"indices": ["globex_x"], "queries": []}}]);
    refused(send(&a, "POST", MONITORS, Some(&docs.to_string())));
    // A model trained on another cluster's index is refused.
    let train = json!({
        "training_index": "globex_x", "training_field": "v", "dimension": 3,
        "method": {"name": "ivf", "engine": "faiss", "space_type": "l2",
            "parameters": {"nlist": 4, "nprobes": 2}}
    })
    .to_string();
    refused(send(
        &a,
        "POST",
        "/_plugins/_knn/models/m1/_train",
        Some(&train),
    ));
    // A pattern is not placed: k-NN judges it as before.
    let pattern = train.replace("globex_x", "globex*");
    let (status, text) = send(
        &a,
        "POST",
        "/_plugins/_knn/models/m2/_train",
        Some(&pattern),
    );
    assert!(!text.contains(ELSEWHERE), "{status} {text}");
    assert!(text.contains("Invalid index name"), "{status} {text}");
}
