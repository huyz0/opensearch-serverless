//! The rollover and snapshot actions, and the cron transition condition.

use super::*;
use backend::Unsupported;
use serde_json::json;
use std::sync::Arc;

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
    fn set_closed(&self, index: &str, closed: bool) -> Result<(), String> {
        self.0
            .lock()
            .unwrap()
            .push(format!("closed {closed} {index}"));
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

fn cron_policy(cron: Value) -> Value {
    json!({"policy_id":"p","default_state":"a","states":[
        {"name":"a","actions":[],"transitions":[{"state_name":"b","conditions":{"cron":cron}}]},
        {"name":"b","actions":[],"transitions":[]}]})
}

#[test]
fn a_cron_transition_waits_for_the_next_match_after_the_state_began() {
    // the state began at 2024-03-10 00:00 UTC; "30 6 * * *" next matches 06:30
    let began = 1_710_028_800_000_i64;
    let due = began + 390 * 60_000;
    let mut r = started();
    r["state"]["start_time"] = json!(began);
    let p = cron_policy(json!({"expression":"30 6 * * *","timezone":"UTC"}));
    let early = evaluate(&r, &p, due - 1, &Unsupported);
    assert_eq!(early.record["step"]["step_status"], "condition_not_met");
    assert_eq!(early.next_eval, Some(due));
    let at = evaluate(&r, &p, due, &Unsupported);
    assert_eq!(at.record["state"]["name"], "b");
    // no zone is UTC; a zone the database lacks never fires
    let utc = evaluate(
        &r,
        &cron_policy(json!({"expression":"30 6 * * *"})),
        due,
        &Unsupported,
    );
    assert_eq!(utc.record["state"]["name"], "b");
    let bad = evaluate(
        &r,
        &cron_policy(json!({"expression":"30 6 * * *","timezone":"No/Where"})),
        due,
        &Unsupported,
    );
    assert_eq!(bad.next_eval, None);
}

/// A backend whose rollover never answers until released.
struct Hangs(Arc<std::sync::atomic::AtomicBool>);

impl Backend for Hangs {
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
    fn snapshot(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn rollover(&self, _: &str) -> Result<(), String> {
        while !self.0.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        Ok(())
    }
}

#[test]
fn an_action_past_its_limit_fails_the_step_and_is_retried_as_the_policy_says() {
    use std::sync::atomic::{AtomicBool, AtomicU64};
    let release = Arc::new(AtomicBool::new(false));
    let backend = timed::TimedBackend::new(
        Arc::new(Hangs(Arc::clone(&release))),
        Arc::new(AtomicU64::new(30)),
    );
    let p = policy(
        json!({"rollover":{"min_index_age":"1s"},"retry":{"count":2,"delay":"1m","backoff":"constant"}}),
    );
    let s = evaluate(&started(), &p, 2000, &backend);
    release.store(true, std::sync::atomic::Ordering::Relaxed);
    assert_eq!(s.record["step"]["step_status"], "failed");
    let message = s.record["info"]["message"].as_str().unwrap_or_default();
    assert!(message.contains("timed out"), "{message}");
    // a retry is counted and the next evaluation waits out the delay
    assert_eq!(s.record["retry_info"]["consumed_retries"], 1);
    assert_eq!(s.next_eval, Some(2000 + 60_000));
}

// docs/specs/ism-noop-actions AC-3: a skipped action completes with a message and asks the backend nothing.
#[test]
fn force_merge_and_index_priority_complete_as_skipped_without_a_backend_call() {
    for (action, step) in [
        (
            json!({"force_merge":{"max_num_segments":1}}),
            "attempt_force_merge",
        ),
        (
            json!({"index_priority":{"priority":5}}),
            "attempt_set_index_priority",
        ),
        (
            json!({"allocation":{"require":{"box":"hot"}}}),
            "attempt_allocation",
        ),
    ] {
        let asked = Asked::default();
        let s = evaluate(&started(), &policy(action), 2000, &asked);
        assert!(asked.0.lock().unwrap().is_empty(), "{step}");
        assert_eq!(s.record["step"]["name"], step);
        assert_eq!(s.record["step"]["step_status"], "completed");
        assert!(
            s.record["info"]["message"]
                .as_str()
                .unwrap()
                .starts_with("Skipped "),
            "{}",
            s.record["info"]
        );
    }
}

// docs/specs/index-close-open AC-6: close and open ask the backend to set and lift the blocks, and the default backend fails the step.
#[test]
fn close_and_open_set_and_lift_the_blocks_and_a_backend_without_them_fails_the_step() {
    for (action, step, asked) in [
        ("close", "attempt_close", "closed true logs-1"),
        ("open", "attempt_open", "closed false logs-1"),
    ] {
        let p = policy(json!({ action: {} }));
        let backend = Asked::default();
        let s = evaluate(&started(), &p, 2000, &backend);
        assert_eq!(*backend.0.lock().unwrap(), [asked]);
        assert_eq!(s.record["step"]["name"], step);
        assert_eq!(s.record["step"]["step_status"], "completed");
        let s = evaluate(&started(), &p, 2000, &Unsupported);
        assert_eq!(s.record["step"]["step_status"], "failed", "{action}");
    }
}
