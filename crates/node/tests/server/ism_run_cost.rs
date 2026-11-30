//! docs/specs/ism AC-9 and AC-10: what the runner costs in requests.

use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::DocKind;
use oss_meta::{DocSet, ScheduleRegistry};
use oss_node::ism_run::backend::Unsupported;
use oss_node::ism_run::schedule::{NAMESPACE, Scheduler, TENANT};
use oss_testkit::budget;
use serde_json::json;

const BUF: usize = 1 << 16;

fn requests(s: &Emulator) -> u64 {
    S3Op::ALL.iter().map(|op| s.meter().count(*op)).sum()
}

/// `count` managed indices whose policy moves them on after a day.
fn managed(count: usize) -> Arc<Emulator> {
    let s = Arc::new(Emulator::new(1 << 30, 3));
    let dynstore = || Arc::clone(&s) as Arc<dyn BlobStore>;
    let policy = json!({"seq_no":1,"policy":{"policy_id":"p","default_state":"hot","states":[
        {"name":"hot","actions":[],"transitions":[{"state_name":"ro","conditions":{"min_index_age":"1d"}}]},
        {"name":"ro","actions":[],"transitions":[]}]}});
    let mut marker = vec![0u8; BUF];
    DocSet::new(dynstore(), "", DocKind::IsmPolicies)
        .unwrap()
        .put("p", policy.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    let set = DocSet::new(dynstore(), "", DocKind::IsmManaged).unwrap();
    for i in 0..count {
        let name = format!("logs-{i}");
        let record = json!({"policy_id":"p","index":name,"index_uuid":"u","index_creation_date":1_000,
            "state":{"name":"hot","start_time":1_000},"enabled":true});
        set.put(&name, record.to_string().as_bytes(), false, &mut marker)
            .unwrap();
    }
    ScheduleRegistry::in_namespace(dynstore(), "", NAMESPACE)
        .unwrap()
        .register(TENANT)
        .unwrap();
    s
}

fn node(s: &Arc<Emulator>) -> Scheduler {
    let store = Arc::clone(s) as Arc<dyn BlobStore>;
    Scheduler::new(&store, "", Arc::new(Unsupported), "a", 60_000, BUF).unwrap()
}

// AC-9: no poll per index
#[test]
fn a_tick_with_nothing_due_costs_no_request_whatever_the_index_count() {
    for count in [1, 40] {
        let s = managed(count);
        let n = node(&s);
        // the first ticks refresh, initialise each index and settle it on its day
        for step in 0..3 {
            n.tick(1_000 + step, &["a"]).unwrap();
        }
        let before = requests(&s);
        n.tick(2_000, &["a"]).unwrap();
        n.tick(3_000, &["a"]).unwrap();
        budget::check(
            "ism.idle_tick.requests",
            requests(&s) - before,
            &format!("two ticks inside the refresh window with {count} managed indices, none due"),
        );
        assert_eq!(s.meter().count(S3Op::List), 0);
    }
}

// AC-10
#[test]
fn a_step_costs_its_claim_and_its_record_update() {
    let s = managed(1);
    let n = node(&s);
    n.tick(1_000, &["a"]).unwrap();
    let before = requests(&s);
    let report = n.tick(1_001, &["a"]).unwrap();
    assert_eq!(report.evaluated, ["logs-0"]);
    budget::check(
        "ism.step.requests",
        requests(&s) - before,
        "one step that changes the record: the claim, the re-read and the record update",
    );
    // the step changed the set, so the next refresh reloads it; the one after
    // that finds it unchanged
    n.tick(1_000 + 61_000, &["a"]).unwrap();
    let before = requests(&s);
    let report = n.tick(1_000 + 122_000, &["a"]).unwrap();
    assert!(report.refreshed && report.evaluated.is_empty());
    budget::check(
        "ism.refresh.requests",
        requests(&s) - before,
        "a refresh with one managed index and nothing due",
    );
    assert_eq!(s.meter().count(S3Op::List), 0);
}

// AC-9: an idle node pays one read a minute, not the registry's shards
#[test]
fn a_refresh_with_no_managed_index_costs_one_read() {
    let s = managed(0);
    let n = node(&s);
    let before = requests(&s);
    let report = n.tick(1_000, &["a"]).unwrap();
    assert!(report.refreshed && report.evaluated.is_empty());
    budget::check(
        "ism.refresh_empty.requests",
        requests(&s) - before,
        "a refresh when no policy was ever attached",
    );
    assert_eq!(s.meter().count(S3Op::List), 0);
}
