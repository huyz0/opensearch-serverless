//! docs/specs/anomaly-detection slice 9: the tasks search answers from the
//! task index, and as the plugin's empty one does when nothing wrote it.

use std::sync::{Arc, Mutex};

use oss_node::ad_route::WindowSearch;
use oss_rest::{Exception, RestError};
use serde_json::{Value, json};

use super::ad_routes::{ROOT, call, json_of, rig_with};

/// Answers every search with `answer`, and remembers what it was asked.
struct Index {
    answer: Result<Value, u16>,
    asked: Mutex<Vec<(Vec<String>, Value)>>,
}

impl WindowSearch for Index {
    fn search(&self, indices: &[String], body: &Value) -> Result<Value, RestError> {
        self.asked
            .lock()
            .unwrap()
            .push((indices.to_vec(), body.clone()));
        self.answer.clone().map_err(|status| {
            RestError::exception(
                status,
                Exception::new("index_not_found_exception", "no such index"),
            )
        })
    }
}

fn rig(answer: Result<Value, u16>) -> (super::ad_routes::Rig, Arc<Index>) {
    let search = Arc::new(Index {
        answer,
        asked: Mutex::new(Vec::new()),
    });
    (rig_with(Some(Arc::clone(&search) as _)), search)
}

#[test]
fn a_missing_task_index_answers_no_hits_and_an_empty_bucket_list_for_each_terms_aggregation() {
    let (rig, search) = rig(Err(404));
    let body = json!({"size": 0, "aggs": {
        "types": {"terms": {"field": "task_type"}},
        "latest": {"max": {"field": "execution_start_time"}}
    }});
    let got = call(
        &rig,
        "POST",
        &format!("{ROOT}/detectors/tasks/_search"),
        Some(&body),
    );
    assert_eq!(got.status, 200);
    let answer = json_of(&got);
    assert_eq!(
        answer["hits"]["total"],
        json!({"value": 0, "relation": "eq"})
    );
    assert_eq!(answer["hits"]["hits"], json!([]));
    assert_eq!(
        answer["aggregations"],
        json!({"types": {"doc_count_error_upper_bound": 0, "sum_other_doc_count": 0, "buckets": []}}),
        "a terms aggregation is answered, one of another kind is not invented"
    );
    let asked = search.asked.lock().unwrap();
    assert_eq!(asked[0].0, vec![".opendistro-anomaly-detection-state"]);
    assert_eq!(asked[0].1, body);
}

#[test]
fn a_body_with_no_aggregation_has_none_in_the_answer_and_a_get_is_served_too() {
    let (rig, _) = rig(Err(404));
    let got = call(
        &rig,
        "GET",
        &format!("{ROOT}/detectors/tasks/_search"),
        None,
    );
    assert_eq!(got.status, 200);
    assert!(json_of(&got).get("aggregations").is_none());
}

#[test]
fn an_answer_of_the_index_is_passed_through_and_another_failure_is_not_hidden() {
    let found = json!({"hits": {"total": {"value": 1, "relation": "eq"}, "hits": [{"_id": "t"}]}});
    let (rig_ok, _) = rig(Ok(found.clone()));
    let got = call(
        &rig_ok,
        "POST",
        &format!("{ROOT}/detectors/tasks/_search"),
        Some(&json!({})),
    );
    assert_eq!(json_of(&got), found);
    let (rig_bad, _) = rig(Err(500));
    let got = call(
        &rig_bad,
        "POST",
        &format!("{ROOT}/detectors/tasks/_search"),
        Some(&json!({})),
    );
    assert_eq!(got.status, 500);
}

#[test]
fn a_body_that_is_not_json_is_a_400() {
    let (rig, _) = rig(Err(404));
    let got = crate::support::request(
        rig.server.local_addr(),
        "POST",
        &format!("{ROOT}/detectors/tasks/_search"),
        Some(b"{not json"),
    );
    assert_eq!(got.status, 400);
}
