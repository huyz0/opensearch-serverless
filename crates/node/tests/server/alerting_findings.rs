//! The findings search over what document monitors wrote: the tenant's
//! monitors only, filtered, sorted and paged, and empty before any finding.

use std::sync::{Arc, Mutex};

use oss_node::ad_route::WindowSearch;
use oss_rest::{Exception, RestError};
use serde_json::{Value, json};

use crate::alerting_routes::{BASE, call, monitor, rig_with};

/// An index of findings: a hit for each stored finding whose monitor the
/// query names, and the refusal of a missing index while it holds none.
#[derive(Default)]
struct Findings(Mutex<Vec<Value>>);

impl WindowSearch for Findings {
    fn search(&self, indices: &[String], body: &Value) -> Result<Value, RestError> {
        assert_eq!(indices, [".opensearch-alerting-finding-history-write"]);
        if self.0.lock().unwrap().is_empty() {
            return Err(RestError::exception(
                404,
                Exception::new("index_not_found_exception", "no such index"),
            ));
        }
        let wanted = body["query"]["bool"]["filter"][0]["terms"]["monitor_id.keyword"].to_string();
        let hits: Vec<Value> = self
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|h| {
                let only = &body["query"]["bool"]["filter"][1]["ids"]["values"][0];
                only.is_null() || *only == h["_id"]
            })
            .filter(|h| wanted.contains(h["_source"]["monitor_id"].as_str().unwrap_or("-")))
            .cloned()
            .collect();
        Ok(json!({"hits": {"hits": hits}}))
    }
}

fn hit(id: &str, monitor: &str, doc: &str, at: i64) -> Value {
    json!({"_id": id, "_source": {"monitor_id": monitor, "related_doc_ids": [doc], "timestamp": at}})
}

#[test]
fn a_findings_search_lists_only_the_tenants_findings_filtered_sorted_and_paged() {
    let held = Arc::new(Findings::default());
    let r = rig_with(Arc::clone(&held) as _);
    let url = |q: &str| format!("/_plugins/_alerting/findings/_search{q}");
    let (status, none) = call(&r, "GET", &url(""), None);
    assert_eq!(
        (status, &none["total_findings"], &none["findings"]),
        (200, &json!(0), &json!([])),
        "{none}"
    );
    let (_, made) = call(&r, "POST", BASE, Some(&monitor("m", false)));
    let mine = made["_id"].as_str().expect("id").to_owned();
    *held.0.lock().unwrap() = vec![
        hit("f2", &mine, "doc~2", 20),
        hit("f1", &mine, "doc~1", 10),
        hit("f3", "someone-elses", "doc~3", 30),
    ];
    let ids = |body: &Value| -> Vec<String> {
        body["findings"]
            .as_array()
            .expect("findings")
            .iter()
            .map(|f| f["id"].as_str().expect("id").to_owned())
            .collect()
    };
    let (status, all) = call(&r, "GET", &url(""), None);
    assert_eq!(status, 200, "{all}");
    assert_eq!(
        (all["total_findings"].as_i64(), ids(&all)),
        (Some(2), vec!["f1".to_owned(), "f2".to_owned()])
    );
    assert_eq!(all["findings"][0]["related_doc_ids"], json!(["doc~1"]));
    let (_, newest) = call(
        &r,
        "GET",
        &url("?sortString=timestamp&sortOrder=desc&size=1"),
        None,
    );
    assert_eq!(
        (newest["total_findings"].as_i64(), ids(&newest)),
        (Some(2), vec!["f2".to_owned()])
    );
    let (_, second) = call(&r, "GET", &url("?startIndex=1&size=1"), None);
    assert_eq!(ids(&second), vec!["f2".to_owned()]);
    let (_, searched) = call(&r, "GET", &url("?searchString=doc~1"), None);
    assert_eq!(ids(&searched), vec!["f1".to_owned()]);
    let (_, one) = call(&r, "GET", &url("?findingId=f2"), None);
    assert_eq!(ids(&one), vec!["f2".to_owned()]);
}
