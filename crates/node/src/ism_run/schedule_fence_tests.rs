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

#[test]
fn a_step_whose_memory_does_not_fit_is_skipped_counted_and_run_once_it_fits() {
    use oss_mem::{BudgetConfig, MemoryBudget, Pool};
    let s = store();
    super::schedule_tests::attach(&s, "logs", 1_000);
    let tight = MemoryBudget::new(
        &BudgetConfig::new(64)
            .with_pool(Pool::OpenIndexes, 64)
            .unwrap(),
    );
    let n = Scheduler::new(
        &dynstore(&s),
        "",
        Arc::new(super::backend::Unsupported),
        "a",
        60_000,
        BUF,
    )
    .unwrap()
    .with_budget(tight);
    let report = n.tick(1_000, &["a"]).unwrap();
    assert!(report.evaluated.is_empty(), "nothing runs without memory");
    assert_eq!(n.skipped(), 1, "the skipped step is counted");
    assert!(
        record(&s, "logs")["info"].is_null(),
        "and the record is untouched"
    );
    let roomy = MemoryBudget::new(
        &BudgetConfig::new(1 << 30)
            .with_pool(Pool::OpenIndexes, 1 << 30)
            .unwrap(),
    );
    let n = Scheduler::new(
        &dynstore(&s),
        "",
        Arc::new(super::backend::Unsupported),
        "a",
        60_000,
        BUF,
    )
    .unwrap()
    .with_budget(roomy);
    assert_eq!(n.tick(1_001, &["a"]).unwrap().evaluated, ["logs"]);
    assert_eq!(n.skipped(), 0);
}

#[test]
fn two_nodes_that_each_think_they_own_every_index_run_each_step_once() {
    let s = store();
    super::schedule_tests::attach(&s, "i000", 1_000);
    let mut marker = vec![0u8; BUF];
    let set = DocSet::new(dynstore(&s), "", DocKind::IsmManaged).unwrap();
    for k in 1..200 {
        let name = format!("i{k:03}");
        let record = json!({"policy_id":"p","index":name,"index_uuid":"u","index_creation_date":1_000,
            "state":{"name":"hot","start_time":1_000},"enabled":true});
        set.put(&name, record.to_string().as_bytes(), false, &mut marker)
            .unwrap();
    }
    // each node's view of the live nodes is only itself, so both own all 200
    let a = Arc::new(super::schedule_tests::node(&s, "a"));
    let b = Arc::new(super::schedule_tests::node(&s, "b"));
    let run = |n: Arc<Scheduler>, me: &'static str| {
        std::thread::spawn(move || n.tick(1_000, &[me]).unwrap())
    };
    let (ra, rb) = (run(Arc::clone(&a), "a"), run(Arc::clone(&b), "b"));
    let (ra, rb) = (ra.join().unwrap(), rb.join().unwrap());
    let mut won: Vec<String> = ra.evaluated.iter().chain(&rb.evaluated).cloned().collect();
    won.sort();
    won.dedup();
    assert_eq!(
        ra.evaluated.len() + rb.evaluated.len(),
        200,
        "every index's step ran on exactly one node"
    );
    assert_eq!(won.len(), 200, "and none on both");
    assert_eq!(
        ra.lost.len() + rb.lost.len(),
        200,
        "the other node lost each claim"
    );
    for k in [0, 99, 199] {
        let r = record(&s, &format!("i{k:03}"));
        assert_eq!(r["info"]["message"], "Successfully initialized policy: p");
    }
}
