use std::sync::Arc;

use oss_blob::{BlobStore, Emulator, S3Op};
use oss_format::DocKind;
use oss_meta::{DocSet, ScheduleRegistry};
use serde_json::{Value, json};

use super::backend::Unsupported;
use super::schedule::{NAMESPACE, Scheduler, TENANT};

const DAY: i64 = 86_400_000;
pub(super) const BUF: usize = 1 << 16;

pub(super) fn store() -> Arc<Emulator> {
    Arc::new(Emulator::new(1 << 30, 3))
}

pub(super) fn dynstore(s: &Arc<Emulator>) -> Arc<dyn BlobStore> {
    Arc::clone(s) as Arc<dyn BlobStore>
}

fn requests(s: &Emulator) -> u64 {
    S3Op::ALL.iter().map(|op| s.meter().count(*op)).sum()
}

/// A policy `p` that moves `hot` to `ro` after a day, and one managed index.
pub(super) fn attach(s: &Arc<Emulator>, index: &str, created: i64) {
    attach_on(s, index, created, json!({"min_index_age":"1d"}));
}

/// [`attach`], the transition's conditions being `conditions`.
fn attach_on(s: &Arc<Emulator>, index: &str, created: i64, conditions: Value) {
    let policy = json!({"seq_no":1,"policy":{"policy_id":"p","default_state":"hot","states":[
        {"name":"hot","actions":[],"transitions":[{"state_name":"ro","conditions":conditions}]},
        {"name":"ro","actions":[{"read_only":{}}],"transitions":[]}]}});
    let mut marker = vec![0u8; BUF];
    DocSet::new(dynstore(s), "", DocKind::IsmPolicies)
        .unwrap()
        .put("p", policy.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    let record = json!({"policy_id":"p","index":index,"index_uuid":"u","index_creation_date":created,
        "state":{"name":"hot","start_time":created},"enabled":true});
    DocSet::new(dynstore(s), "", DocKind::IsmManaged)
        .unwrap()
        .put(index, record.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    ScheduleRegistry::in_namespace(dynstore(s), "", NAMESPACE)
        .unwrap()
        .register(TENANT)
        .unwrap();
}

pub(super) fn record(s: &Arc<Emulator>, index: &str) -> Value {
    let mut marker = vec![0u8; BUF];
    let mut doc = vec![0u8; DocKind::IsmManaged.max_doc_bytes()];
    let n = DocSet::new(dynstore(s), "", DocKind::IsmManaged)
        .unwrap()
        .get(index, &mut marker, &mut doc)
        .unwrap()
        .expect("a record");
    serde_json::from_slice(&doc[..n]).unwrap()
}

pub(super) fn node(s: &Arc<Emulator>, name: &str) -> Scheduler {
    Scheduler::new(&dynstore(s), "", Arc::new(Unsupported), name, 60_000, BUF).unwrap()
}

#[test]
fn a_tenant_with_no_managed_index_is_never_read_past_the_registry() {
    let s = store();
    let n = node(&s, "a");
    let r = n.tick(1_000, &["a"]).unwrap();
    assert!(r.refreshed && r.evaluated.is_empty());
}

#[test]
fn a_hint_makes_the_next_tick_read_what_a_peer_registered() {
    let s = store();
    let n = node(&s, "a");
    assert!(n.tick(1_000, &["a"]).unwrap().refreshed);
    attach(&s, "logs", 1_000);
    // Inside the refresh period the node does not see it.
    let r = n.tick(1_001, &["a"]).unwrap();
    assert!(!r.refreshed && r.evaluated.is_empty());
    n.refresh_soon();
    let r = n.tick(1_002, &["a"]).unwrap();
    assert!(r.refreshed);
    assert_eq!(r.evaluated, ["logs"]);
}

#[test]
fn an_index_is_initialised_then_waits_then_transitions_at_its_derived_time() {
    let s = store();
    attach(&s, "logs", 1_000);
    let n = node(&s, "a");
    assert_eq!(n.tick(1_000, &["a"]).unwrap().evaluated, ["logs"]);
    assert_eq!(
        record(&s, "logs")["info"]["message"],
        "Successfully initialized policy: p"
    );
    assert_eq!(n.tick(1_001, &["a"]).unwrap().evaluated, ["logs"]);
    let waiting = record(&s, "logs");
    assert_eq!(waiting["step"]["step_status"], "condition_not_met");
    assert_eq!(waiting["next_eval"], 1_000 + DAY);

    let before = requests(&s);
    let r = n.tick(1_002, &["a"]).unwrap();
    assert!(!r.refreshed && r.evaluated.is_empty());
    assert_eq!(requests(&s), before, "nothing due costs no request");

    assert_eq!(n.tick(1_000 + DAY, &["a"]).unwrap().evaluated, ["logs"]);
    assert_eq!(record(&s, "logs")["state"]["name"], "ro");
}

#[test]
fn only_the_owner_evaluates_and_a_split_view_is_settled_by_the_claim() {
    let s = store();
    attach(&s, "logs", 1_000);
    let (a, b) = (node(&s, "a"), node(&s, "b"));
    let both = ["a", "b"];
    let ra = a.tick(1_000, &both).unwrap();
    let rb = b.tick(1_000, &both).unwrap();
    assert_eq!(ra.evaluated.len() + rb.evaluated.len(), 1, "one owner");

    // each believes it is alone: both own the index, one wins the slot
    let s = store();
    attach(&s, "logs", 1_000);
    let (a, b) = (node(&s, "a"), node(&s, "b"));
    b.tick(500, &["b"]).unwrap();
    let ra = a.tick(1_000, &["a"]).unwrap();
    let rb = b.tick(1_000, &["b"]).unwrap();
    assert_eq!(ra.evaluated, ["logs"]);
    assert_eq!(rb.lost, ["logs"]);
    assert!(rb.evaluated.is_empty());
    assert!(
        b.tick(1_005, &["b"]).unwrap().lost.is_empty(),
        "a lost slot is not claimed again every tick"
    );
}

#[test]
fn a_slot_claimed_by_a_node_that_died_is_evaluated_by_a_later_tick() {
    let s = store();
    attach(&s, "logs", 1_000);
    let b = node(&s, "b");
    assert_eq!(b.tick(1_000, &["b"]).unwrap().evaluated, ["logs"]);
    assert_eq!(b.tick(1_001, &["b"]).unwrap().evaluated, ["logs"]);
    let due = 1_000 + DAY;
    // another node wins the slot and dies before it writes the outcome
    let registry = ScheduleRegistry::in_namespace(dynstore(&s), "", NAMESPACE).unwrap();
    assert!(
        registry
            .claim(TENANT, "logs", u64::try_from(due).unwrap(), None)
            .unwrap()
            .won
    );
    let mut evaluated = false;
    for k in 0..40 {
        let at = due + k * 60_000;
        evaluated |= !b.tick(at, &["b"]).unwrap().evaluated.is_empty();
    }
    assert!(evaluated, "the abandoned slot is taken again");
    assert_eq!(record(&s, "logs")["state"]["name"], "ro");
}

#[test]
fn two_hundred_indices_due_in_one_slot_all_complete_at_a_bounded_cost_each() {
    let s = store();
    attach(&s, "i000", 1_000);
    let mut marker = vec![0u8; BUF];
    let set = DocSet::new(dynstore(&s), "", DocKind::IsmManaged).unwrap();
    for k in 1..200 {
        let name = format!("i{k:03}");
        let record = json!({"policy_id":"p","index":name,"index_uuid":"u","index_creation_date":1_000,
            "state":{"name":"hot","start_time":1_000},"enabled":true});
        set.put(&name, record.to_string().as_bytes(), false, &mut marker)
            .unwrap();
    }
    let n = node(&s, "a");
    let before = requests(&s);
    let done = n.tick(1_000, &["a"]).unwrap();
    assert_eq!(done.evaluated.len(), 200, "every index runs its step");
    assert!(done.lost.is_empty());
    let spent = requests(&s) - before;
    // the refresh reads each record once, then a claim and a record update
    // fenced on the version read, which costs what a plain write costs:
    // linear in the indices, ten an index in the emulator
    assert!(spent <= 200 * 11, "{spent} requests for 200 steps");
    for k in [0, 99, 199] {
        let r = record(&s, &format!("i{k:03}"));
        assert_eq!(r["info"]["message"], "Successfully initialized policy: p");
    }
}

#[test]
fn a_poke_with_the_count_makes_a_waiting_index_due_and_costs_no_request() {
    let s = store();
    attach_on(&s, "logs", 1_000, json!({"min_doc_count":100}));
    let n = node(&s, "a");
    n.tick(1_000, &["a"]).unwrap();
    assert_eq!(n.tick(1_001, &["a"]).unwrap().evaluated, ["logs"]);
    assert_eq!(
        record(&s, "logs")["step"]["step_status"],
        "condition_not_met"
    );
    // nothing is due, and the index is not asked after
    let before = requests(&s);
    assert!(n.tick(1_002, &["a"]).unwrap().evaluated.is_empty());
    assert_eq!(requests(&s), before);
    // a count short of the wanted one evaluates and waits again
    assert!(n.poke("logs", 40, 2_000_000));
    assert_eq!(n.tick(2_000_000, &["a"]).unwrap().evaluated, ["logs"]);
    assert_eq!(record(&s, "logs")["state"]["name"], "hot");
    assert!(n.poke("logs", 100, 3_000_000));
    assert_eq!(n.tick(3_000_000, &["a"]).unwrap().evaluated, ["logs"]);
    assert_eq!(record(&s, "logs")["state"]["name"], "ro");
    assert!(
        !n.poke("elsewhere", 5, 3_000_001),
        "an index it does not own"
    );
}

#[test]
fn a_scheduler_names_the_count_an_index_waits_on_and_only_then() {
    let s = store();
    attach_on(&s, "counted", 1_000, json!({"min_doc_count":100}));
    let n = node(&s, "a");
    assert_eq!(
        n.wanted_count("counted"),
        None,
        "nothing is loaded before a pass"
    );
    n.tick(1_000, &["a"]).unwrap();
    assert_eq!(n.wanted_count("counted"), Some(100));
    assert_eq!(
        n.wanted_count("elsewhere"),
        None,
        "an index it does not own"
    );

    let aged = store();
    attach(&aged, "old", 1_000);
    let m = node(&aged, "a");
    m.tick(1_000, &["a"]).unwrap();
    assert_eq!(m.wanted_count("old"), None, "an age is not a count");
}

/// A backend that deletes what it is asked to and remembers it.
#[derive(Default)]
struct Deleting(std::sync::Mutex<Vec<String>>);

impl super::backend::Backend for Deleting {
    fn set_read_only(&self, _index: &str, _on: bool) -> Result<(), String> {
        Ok(())
    }

    fn set_replicas(&self, _index: &str, _n: u32) -> Result<(), String> {
        Ok(())
    }

    fn delete(&self, index: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(index.to_owned());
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
fn a_deleted_index_leaves_the_managed_set() {
    let s = store();
    let policy = json!({"seq_no":1,"policy":{"policy_id":"p","default_state":"gone","states":[
        {"name":"gone","actions":[{"delete":{}}],"transitions":[]}]}});
    let mut marker = vec![0u8; BUF];
    DocSet::new(dynstore(&s), "", DocKind::IsmPolicies)
        .unwrap()
        .put("p", policy.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    let record = json!({"policy_id":"p","index":"logs","index_uuid":"u","index_creation_date":1,
        "state":{"name":"gone","start_time":1},"enabled":true,
        "info":{"message":"Successfully initialized policy: p"},"next_eval":1000});
    DocSet::new(dynstore(&s), "", DocKind::IsmManaged)
        .unwrap()
        .put("logs", record.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    ScheduleRegistry::in_namespace(dynstore(&s), "", NAMESPACE)
        .unwrap()
        .register(TENANT)
        .unwrap();
    let backend = Arc::new(Deleting::default());
    let n = Scheduler::new(
        &dynstore(&s),
        "",
        Arc::clone(&backend) as _,
        "a",
        60_000,
        BUF,
    )
    .unwrap();
    assert_eq!(n.tick(1_000, &["a"]).unwrap().evaluated, ["logs"]);
    assert_eq!(*backend.0.lock().unwrap(), ["logs"]);
    let names = DocSet::new(dynstore(&s), "", DocKind::IsmManaged)
        .unwrap()
        .names(&mut marker)
        .unwrap();
    assert!(names.is_empty(), "{names:?}");
    n.tick(1_001, &["a"]).unwrap();
    assert_eq!(backend.0.lock().unwrap().len(), 1, "deleted once");
}

#[test]
fn a_changed_policy_is_applied_and_the_next_step_runs_under_the_new_policy() {
    let s = store();
    attach(&s, "logs", 1_000);
    let other = json!({"seq_no":1,"policy":{"policy_id":"q","default_state":"cold","states":[
        {"name":"cold","actions":[],"transitions":[{"state_name":"gone","conditions":{"min_index_age":"2d"}}]},
        {"name":"gone","actions":[],"transitions":[]}]}});
    let mut marker = vec![0u8; BUF];
    DocSet::new(dynstore(&s), "", DocKind::IsmPolicies)
        .unwrap()
        .put("q", other.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    let n = node(&s, "a");
    n.tick(1_000, &["a"]).unwrap();
    let mut asked = record(&s, "logs");
    asked["change_policy"] = json!({"policy_id":"q","state":"cold"});
    DocSet::new(dynstore(&s), "", DocKind::IsmManaged)
        .unwrap()
        .put("logs", asked.to_string().as_bytes(), false, &mut marker)
        .unwrap();
    // an outside change is seen at the next refresh, then applied; the next
    // refresh loads the new policy, under which the following step runs
    n.tick(61_100, &["a"]).unwrap();
    let changed = record(&s, "logs");
    assert_eq!(changed["policy_id"], "q");
    assert_eq!(changed["state"]["name"], "cold");
    assert!(changed["change_policy"].is_null());
    n.tick(121_200, &["a"]).unwrap();
    n.tick(121_201, &["a"]).unwrap();
    assert_eq!(
        record(&s, "logs")["next_eval"],
        1_000 + 2 * DAY,
        "the wait is the new policy's"
    );
}

/// A document sink that remembers what it was given, or refuses it.
#[derive(Default)]
struct Written {
    docs: std::sync::Mutex<Vec<(String, Value)>>,
    refuse: bool,
}

impl oss_ext::doc_sink::DocSink for Written {
    fn index(
        &self,
        index: &str,
        docs: &[oss_ext::doc_sink::Doc],
    ) -> Result<Vec<oss_ext::doc_sink::DocResult>, oss_ext::host::HostError> {
        if self.refuse {
            return Err(oss_ext::host::HostError::Budget);
        }
        let mut seen = self.docs.lock().unwrap();
        for d in docs {
            seen.push((index.to_owned(), serde_json::from_slice(&d.source).unwrap()));
        }
        Ok(docs
            .iter()
            .map(|_| oss_ext::doc_sink::DocResult {
                id: "x".to_owned(),
                status: 201,
            })
            .collect())
    }
}

#[test]
fn a_step_that_changes_the_record_leaves_a_history_doc_and_an_idle_one_leaves_none() {
    let s = store();
    attach(&s, "logs", 1_000);
    let sink = Arc::new(Written::default());
    let n = node(&s, "a").with_history(sink.clone());
    n.tick(1_000, &["a"]).unwrap();
    n.tick(1_001, &["a"]).unwrap();
    n.tick(1_002, &["a"]).unwrap();
    let seen = sink.docs.lock().unwrap();
    assert_eq!(
        seen.len(),
        2,
        "the initialise and the first wait; the idle tick writes none"
    );
    let (index, doc) = &seen[0];
    assert_eq!(index, ".opendistro-ism-managed-index-history");
    let meta = &doc["managed_index_meta_data"];
    assert_eq!(meta["index"], "logs");
    assert_eq!(meta["policy_id"], "p");
    assert_eq!(
        meta["info"]["message"],
        "Successfully initialized policy: p"
    );
}

#[test]
fn a_refused_history_write_never_fails_the_step() {
    let s = store();
    attach(&s, "logs", 1_000);
    let sink = Arc::new(Written {
        refuse: true,
        ..Written::default()
    });
    let n = node(&s, "a").with_history(sink);
    assert_eq!(n.tick(1_000, &["a"]).unwrap().evaluated, ["logs"]);
    assert_eq!(
        record(&s, "logs")["info"]["message"],
        "Successfully initialized policy: p"
    );
}

/// docs/specs/job-framework AC-2, AC-9: a listed slot is listed once while it
/// waits, listing claims nothing, and a released one is listed again.
#[test]
fn a_listed_index_is_not_listed_again_and_claims_only_when_it_runs() {
    let s = store();
    attach(&s, "logs", 1_000);
    let n = node(&s, "a");
    let (_, first) = n.collect(1_000, &["a"]).unwrap();
    assert_eq!(first.len(), 1);
    let before = requests(&s);
    let (_, again) = n.collect(1_001, &["a"]).unwrap();
    assert!(again.is_empty(), "a waiting slot is not listed twice");
    assert_eq!(requests(&s), before, "listing makes no request");
    n.release(&first[0]);
    let (_, relisted) = n.collect(1_002, &["a"]).unwrap();
    assert_eq!(relisted.len(), 1);
    let mut report = super::schedule::TickReport::default();
    n.execute(&relisted[0], 1_002, &mut report);
    assert_eq!(report.evaluated, ["logs"]);
    assert_eq!(
        record(&s, "logs")["info"]["message"],
        "Successfully initialized policy: p"
    );
}
