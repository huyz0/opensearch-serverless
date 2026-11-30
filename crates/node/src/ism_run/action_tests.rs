//! The rollover and snapshot actions.

use super::*;
use backend::Unsupported;
use serde_json::json;

fn policy(action: Value) -> Value {
    json!({"policy_id":"p","default_state":"a","states":[
        {"name":"a","actions":[action],"transitions":[{"state_name":"b"}]},
        {"name":"b","actions":[],"transitions":[]}]})
}

fn started() -> Value {
    json!({"index":"logs-1","policy_id":"p","index_creation_date":1000,
        "state":{"name":"a","start_time":5000},"info":{"message":"x"}})
}

/// Records what it is asked and refuses when told to.
#[derive(Default)]
struct Asked(std::sync::Mutex<Vec<String>>, bool);

impl Backend for Asked {
    fn set_read_only(&self, _: &str, _: bool) -> Result<(), String> {
        Ok(())
    }
    fn set_replicas(&self, _: &str, _: u32) -> Result<(), String> {
        Ok(())
    }
    fn delete(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn set_alias(&self, _: &str, _: bool, _: &str, _: Option<bool>) -> Result<(), String> {
        Ok(())
    }
    fn notify(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn rollover(&self, index: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(format!("rollover {index}"));
        if self.1 {
            Err("no alias".to_owned())
        } else {
            Ok(())
        }
    }
    fn snapshot(&self, index: &str, repo: &str, name: &str) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push(format!("snapshot {index} {repo} {name}"));
        Ok(())
    }
}

#[test]
fn a_rollover_waits_for_the_index_age_without_asking_the_backend() {
    let p = policy(json!({"rollover":{"min_index_age":"1s"}}));
    let asked = Asked::default();
    let s = evaluate(&started(), &p, 1500, &asked);
    assert!(asked.0.lock().unwrap().is_empty());
    assert_eq!(s.record["step"]["step_status"], "condition_not_met");
    assert_eq!(
        s.record["info"]["message"],
        "Pending rollover of index [index=logs-1]"
    );
    assert_eq!(s.next_eval, Some(2000));
    assert!(s.record["action_index"].is_null(), "the action has not run");
}

#[test]
fn a_due_rollover_rolls_over_and_a_refusal_fails_the_step() {
    let p = policy(json!({"rollover":{"min_index_age":"1s"}}));
    let asked = Asked::default();
    let s = evaluate(&started(), &p, 2000, &asked);
    assert_eq!(*asked.0.lock().unwrap(), ["rollover logs-1"]);
    assert_eq!(s.record["step"]["name"], "attempt_rollover_step");
    assert_eq!(s.record["step"]["step_status"], "completed");
    assert_eq!(s.record["action_index"], 1);
    let s = evaluate(&started(), &p, 2000, &Asked(Default::default(), true));
    assert_eq!(s.record["step"]["step_status"], "failed");
    assert_eq!(s.record["info"]["message"], "no alias");
}

#[test]
fn a_snapshot_is_named_for_the_state_entry_time() {
    let p = policy(json!({"snapshot":{"repository":"r","snapshot":"nightly"}}));
    let asked = Asked::default();
    let s = evaluate(&started(), &p, 7000, &asked);
    assert_eq!(*asked.0.lock().unwrap(), ["snapshot logs-1 r nightly-5000"]);
    assert_eq!(s.record["step"]["name"], "attempt_snapshot_step");
    assert_eq!(s.record["step"]["step_status"], "completed");
    let bare = policy(json!({"snapshot":{"snapshot":"n"}}));
    let s = evaluate(&started(), &bare, 7000, &Unsupported);
    assert_eq!(s.record["step"]["step_status"], "failed");
}
