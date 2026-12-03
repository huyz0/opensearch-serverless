//! The fence on the runner's record write.

use std::sync::Arc;

use oss_blob::Emulator;
use oss_format::DocKind;
use oss_meta::{DocSet, ScheduleRegistry};
use serde_json::json;

use super::schedule::{NAMESPACE, Scheduler, TENANT};
use super::schedule_tests::{BUF, dynstore, record, store};

/// A backend whose action replaces the record, as a change made while a slow
/// action ran would.
struct Changing(Arc<Emulator>);

impl super::backend::Backend for Changing {
    fn set_read_only(&self, index: &str, _on: bool) -> Result<(), String> {
        let mut changed = record(&self.0, index);
        changed["changed_meanwhile"] = json!(true);
        let mut marker = vec![0u8; BUF];
        DocSet::new(dynstore(&self.0), "", DocKind::IsmManaged)
            .unwrap()
            .put(index, changed.to_string().as_bytes(), false, &mut marker)
            .unwrap();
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

    fn rollover(&self, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn snapshot(&self, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn notify(&self, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn an_outcome_written_over_a_record_that_changed_meanwhile_is_dropped() {
    let s = store();
    let policy = json!({"seq_no":1,"policy":{"policy_id":"p","default_state":"ro","states":[
        {"name":"ro","actions":[{"read_only":{}}],"transitions":[]}]}});
    let mut marker = vec![0u8; BUF];
    DocSet::new(dynstore(&s), "", DocKind::IsmPolicies)
        .unwrap()
        .put("p", policy.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    let record0 = json!({"policy_id":"p","index":"logs","index_uuid":"u","index_creation_date":1,
        "state":{"name":"ro","start_time":1},"enabled":true,
        "info":{"message":"Successfully initialized policy: p"},"next_eval":1000});
    DocSet::new(dynstore(&s), "", DocKind::IsmManaged)
        .unwrap()
        .put("logs", record0.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    ScheduleRegistry::in_namespace(dynstore(&s), "", NAMESPACE)
        .unwrap()
        .register(TENANT)
        .unwrap();
    let n = Scheduler::new(
        &dynstore(&s),
        "",
        Arc::new(Changing(Arc::clone(&s))),
        "a",
        60_000,
        BUF,
    )
    .unwrap();
    n.tick(1_000, &["a"]).unwrap();
    let kept = record(&s, "logs");
    assert_eq!(kept["changed_meanwhile"], true, "the newer record stands");
    assert!(
        kept["action"].is_null(),
        "no outcome written over it: {kept}"
    );
}
