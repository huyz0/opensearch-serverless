//! docs/specs/alerting-workflow-actions: the actions of a chained trigger
//! are sent when its alert is active, throttled, and a failed send leaves the
//! alert in ERROR, as a monitor's.

use crate::alerting_routes::{BASE, call, monitor, rig};
use crate::support;

use std::sync::{Arc, Mutex};

use oss_blob::BlobStore;
use oss_node::ad_route::WindowSearch;
use oss_node::alerting_route::{ActionSender, AlertingService};
use oss_rest::RestError;
use serde_json::{Value, json};

struct Hits;

impl WindowSearch for Hits {
    fn search(&self, _: &[String], _: &Value) -> Result<Value, RestError> {
        Ok(json!({
            "took": 1, "timed_out": false,
            "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
            "hits": {"total": {"value": 4, "relation": "eq"}, "max_score": null, "hits": []},
        }))
    }
}

#[derive(Default)]
struct Sent {
    messages: Mutex<Vec<(String, String)>>,
    fail: Mutex<bool>,
}

impl ActionSender for Sent {
    fn send(&self, destination: &str, text: &str) -> Result<(), String> {
        self.messages
            .lock()
            .unwrap()
            .push((destination.to_owned(), text.to_owned()));
        if *self.fail.lock().unwrap() {
            Err("not found".to_owned())
        } else {
            Ok(())
        }
    }
}

struct World {
    r: crate::alerting_routes::Rig,
    service: AlertingService,
    sent: Arc<Sent>,
    id: String,
    stored: Value,
}

fn world(throttle: bool) -> World {
    world_with(throttle, None)
}

fn world_with(throttle: bool, kinds: Option<Value>) -> World {
    let r = rig();
    let blobs = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let sent = Arc::new(Sent::default());
    let service = AlertingService::new(&blobs, "")
        .with_search(Arc::new(Hits))
        .with_sender(Arc::clone(&sent) as _);
    let (status, made) = call(&r, "POST", BASE, Some(&monitor("delegate", false)));
    assert_eq!(status, 201, "{made}");
    let delegate = made["_id"].as_str().expect("an id").to_owned();
    let workflow = json!({
        "name": "wf", "enabled": false, "workflow_type": "composite",
        "schedule": {"period": {"interval": 5, "unit": "MINUTES"}},
        "inputs": [{"composite_input": {"sequence": {"delegates": [
            {"order": 1, "monitor_id": delegate}]}}}],
        "triggers": [{"chained_alert_trigger": {"id": "ct", "name": "ct", "severity": "1",
            "condition": {"script": {"source": format!("monitor[id={delegate}]"), "lang": "painless"}},
            "actions": [{
                "id": "act", "name": "tell", "destination_id": "cfg-1",
                "message_template": {"source": "{{ctx.monitor.name}} / {{ctx.monitor._id}} / {{ctx.alertGeneratingMonitors.0}}"},
                "throttle_enabled": throttle,
                "throttle": {"value": 60, "unit": "MINUTES"},
            }]}}]
    });
    let mut workflow = workflow;
    if let Some(kinds) = kinds {
        workflow["triggers"][0]["chained_alert_trigger"]["actions"][0]["action_execution_policy"] =
            json!({"action_execution_scope": {"per_alert": {"actionable_alerts": kinds}}});
    }
    let (status, made) = call(&r, "POST", "/_plugins/_alerting/workflows", Some(&workflow));
    assert_eq!(status, 201, "{made}");
    World {
        service,
        sent,
        id: made["_id"].as_str().expect("an id").to_owned(),
        stored: made["workflow"].clone(),
        r,
    }
}

impl World {
    fn run(&self, at: i64) {
        self.service
            .run_scheduled_workflow("_default_", &self.id, &self.stored, at)
            .expect("a run");
    }

    fn alert(&self) -> Value {
        let (_, got) = call(
            &self.r,
            "GET",
            &format!("{BASE}/alerts?workflowIds={}", self.id),
            None,
        );
        got["alerts"][0].clone()
    }
}

// AC-1
#[test]
fn a_chained_trigger_sends_its_action_with_the_workflows_context_and_a_throttle_holds_the_next() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let w = world(true);
    w.run(1_000_000);
    w.run(1_000_000 + 60_000);
    let sent = w.sent.messages.lock().unwrap().clone();
    let delegate =
        w.stored["inputs"][0]["composite_input"]["sequence"]["delegates"][0]["monitor_id"]
            .as_str()
            .expect("delegate")
            .to_owned();
    assert_eq!(
        sent,
        vec![("cfg-1".to_owned(), format!("wf / {} / {delegate}", w.id))],
        "the second run is inside the throttle"
    );
    let alert = w.alert();
    assert_eq!(alert["state"], "ACTIVE", "{alert}");
    assert_eq!(alert["action_execution_results"][0]["action_id"], "act");
    w.run(1_000_000 + 61 * 60_000);
    assert_eq!(w.sent.messages.lock().unwrap().len(), 2);
    oss_reader::painless_switch::set_native_compile(false);
}

// AC-1
#[test]
fn an_unthrottled_chained_action_is_sent_on_every_run() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let w = world(false);
    w.run(1_000_000);
    w.run(1_300_000);
    assert_eq!(w.sent.messages.lock().unwrap().len(), 2);
    oss_reader::painless_switch::set_native_compile(false);
}

// AC-2
#[test]
fn an_action_policy_of_deduped_waits_for_the_second_run_and_new_stops_after_the_first() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let deduped = world_with(false, Some(json!(["DEDUPED"])));
    deduped.run(1_000_000);
    assert_eq!(deduped.sent.messages.lock().unwrap().len(), 0);
    deduped.run(1_300_000);
    assert_eq!(deduped.sent.messages.lock().unwrap().len(), 1);
    let new = world_with(false, Some(json!(["NEW"])));
    new.run(1_000_000);
    new.run(1_300_000);
    assert_eq!(new.sent.messages.lock().unwrap().len(), 1);
    oss_reader::painless_switch::set_native_compile(false);
}

// AC-3
#[test]
fn a_failed_chained_send_leaves_the_alert_in_error_and_it_is_sent_again() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let w = world(true);
    *w.sent.fail.lock().unwrap() = true;
    w.run(1_000_000);
    let alert = w.alert();
    assert_eq!(alert["state"], "ERROR", "{alert}");
    assert!(
        alert["error_message"]
            .as_str()
            .is_some_and(|m| m.contains("tell") && m.contains("not found")),
        "{alert}"
    );
    *w.sent.fail.lock().unwrap() = false;
    w.run(1_000_000 + 60_000);
    assert_eq!(w.sent.messages.lock().unwrap().len(), 2, "tried again");
    assert_eq!(w.alert()["state"], "ACTIVE");
    oss_reader::painless_switch::set_native_compile(false);
}
