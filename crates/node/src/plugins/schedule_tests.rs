//! docs/specs/job-framework slice 5b: a plugin registers jobs and the node
//! calls its `job_run` point once per slot.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use oss_blob::{BlobStore, Emulator};
use oss_ext::CallError;
use oss_ext::host::{HostError, Who};
use oss_ext::manifest::Discovery;
use oss_ext::native::NativeInstance;
use oss_ext::schedule::{ScheduleSink, decode_run};
use oss_meta::PluginJobStore;

use super::{PluginJobKind, PluginSchedules, Policy, Registry};
use crate::job_loop::JobKind;
use crate::lifecycle_bus::Bus;

const MANIFEST: &str = r#"{"plugin":{"id":"mon","version":"1.0.0","api":"1.0"},
"points":[{"name":"rest","version":1},{"name":"job_run","version":1}],
"capabilities":["schedule"],
"schedules":[{"kind":"monitor","min_interval_s":10,"max_jobs_per_tenant":2}]}"#;

#[derive(Default)]
struct Mon(Mutex<Vec<(String, Vec<u8>)>>);

impl NativeInstance for Mon {
    fn manifest(&self) -> Vec<u8> {
        MANIFEST.as_bytes().to_vec()
    }

    fn call(&self, point: &str, input: &[u8], _: usize) -> Result<Vec<u8>, CallError> {
        self.0
            .lock()
            .expect("calls")
            .push((point.to_owned(), input.to_vec()));
        Ok(Vec::new())
    }
}

struct Rig {
    sink: PluginSchedules,
    mon: Arc<Mon>,
    registry: Arc<Registry>,
    store: Arc<dyn BlobStore>,
}

fn rig() -> Rig {
    let mon = Arc::new(Mon::default());
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "mon".to_owned(),
        Arc::clone(&mon) as Arc<dyn NativeInstance>,
    )]);
    let policy = Policy::parse(
        r#"{"plugins":[{"id":"mon","tier":"native","name":"mon","grants":["schedule"]}]}"#,
    )
    .expect("policy");
    let registry = Arc::new(Registry::load(&policy, &linked, &[]));
    let bus = Bus::default();
    bus.set_registry(Arc::clone(&registry));
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));
    Rig {
        sink: PluginSchedules::new(Arc::clone(&store), "d/", bus),
        mon,
        registry,
        store,
    }
}

fn who<'a>(plugin: &'a str, tenant: &'a str) -> Who<'a> {
    Who {
        plugin,
        tenant,
        grants: &[],
    }
}

fn kind(r: &Rig) -> PluginJobKind {
    let plugin = Arc::clone(&r.registry.plugins()[0]);
    let store = r.sink.store("mon", "monitor").expect("declared");
    PluginJobKind::new(
        plugin,
        "monitor",
        store,
        (10, Discovery::Tenant),
        "node-000",
        || 0,
    )
}

#[test]
fn a_plugin_registers_reads_and_deletes_its_own_job() {
    let r = rig();
    let w = who("mon", "acme");
    r.sink.put(&w, "monitor", "m1", 60).expect("put");
    assert_eq!(r.sink.get(&w, "monitor", "m1"), Ok(60));
    r.sink.put(&w, "monitor", "m1", 90).expect("replaced");
    assert_eq!(r.sink.get(&w, "monitor", "m1"), Ok(90));
    r.sink.delete(&w, "monitor", "m1").expect("deleted");
    assert_eq!(r.sink.get(&w, "monitor", "m1"), Err(HostError::Invalid));
    r.sink.delete(&w, "monitor", "m1").expect("again is fine");
}

#[test]
fn a_call_is_held_to_what_the_manifest_declared() {
    let r = rig();
    let w = who("mon", "acme");
    // A kind the manifest did not declare, a period under its floor, a plugin
    // that is not loaded and a call that serves no tenant.
    assert_eq!(r.sink.put(&w, "other", "m", 60), Err(HostError::Invalid));
    assert_eq!(r.sink.put(&w, "monitor", "m", 9), Err(HostError::Invalid));
    assert_eq!(r.sink.put(&w, "monitor", "m", 10), Ok(()));
    assert_eq!(
        r.sink.put(&who("ghost", "acme"), "monitor", "m", 60),
        Err(HostError::Invalid)
    );
    assert_eq!(
        r.sink.put(&who("mon", ""), "monitor", "m", 60),
        Err(HostError::Invalid)
    );
    // The kind's limit is two jobs a tenant; a replacement is not a third.
    assert_eq!(r.sink.put(&w, "monitor", "n", 60), Ok(()));
    assert_eq!(r.sink.put(&w, "monitor", "o", 60), Err(HostError::Budget));
    assert_eq!(r.sink.put(&w, "monitor", "m", 30), Ok(()));
    // A job id too long for the store, and one that is not a path segment.
    assert_eq!(
        r.sink
            .put(&who("mon", "t2"), "monitor", &"x".repeat(129), 60),
        Err(HostError::Invalid)
    );
    assert_eq!(
        r.sink.put(&who("mon", "t2"), "monitor", "a/b", 60),
        Err(HostError::Invalid)
    );
}

#[test]
fn another_tenants_jobs_are_not_visible() {
    let r = rig();
    r.sink
        .put(&who("mon", "a"), "monitor", "m", 60)
        .expect("put");
    assert_eq!(
        r.sink.get(&who("mon", "b"), "monitor", "m"),
        Err(HostError::Invalid)
    );
}

fn calls(r: &Rig) -> Vec<oss_ext::schedule::JobRun> {
    r.mon
        .0
        .lock()
        .expect("calls")
        .iter()
        .filter(|(p, _)| p == "job_run")
        .map(|(_, b)| decode_run(b).expect("a run"))
        .collect()
}

#[test]
fn a_job_runs_once_for_each_slot_after_the_one_it_was_first_seen_in() {
    let r = rig();
    r.sink
        .put(&who("mon", "acme"), "monitor", "m1", 10)
        .expect("put");
    let k = kind(&r);
    // First sight remembers the slot and lists nothing.
    assert!(k.collect(25_000, &[]).is_empty());
    // Inside the listing period nothing is read.
    assert!(k.collect(26_000, &[]).is_empty());
    // The next slot lists the job; running it calls the plugin once.
    let due = k.collect(31_000, &[]);
    assert_eq!(due.len(), 1);
    assert_eq!(k.tenant(&due[0]), "acme");
    k.execute(&due[0], 31_000);
    let got = calls(&r);
    assert_eq!(got.len(), 1);
    assert_eq!(
        (
            got[0].kind.as_str(),
            got[0].tenant.as_str(),
            got[0].id.as_str()
        ),
        ("monitor", "acme", "m1")
    );
    assert_eq!((got[0].slot_start_ms, got[0].slot_end_ms), (30_000, 40_000));
    // Another node listing the same slot loses the claim and calls nothing.
    let other = kind(&r);
    assert!(other.collect(25_000, &[]).is_empty());
    let again = other.collect(31_000, &[]);
    assert_eq!(again.len(), 1);
    other.execute(&again[0], 31_000);
    assert_eq!(calls(&r).len(), 1);
    // The slot after is listed and runs again.
    let next = k.collect(41_000, &[]);
    assert_eq!(next.len(), 1);
    k.execute(&next[0], 41_000);
    assert_eq!(calls(&r).len(), 2);
}

#[test]
fn a_job_the_queue_refused_is_listed_again_and_a_deleted_one_is_not() {
    let r = rig();
    let w = who("mon", "acme");
    r.sink.put(&w, "monitor", "m1", 10).expect("put");
    let k = kind(&r);
    k.collect(25_000, &[]);
    let due = k.collect(31_000, &[]);
    assert_eq!(due.len(), 1);
    k.release(&due[0]);
    assert_eq!(k.collect(37_000, &[]).len(), 1, "listed again in its slot");
    r.sink.delete(&w, "monitor", "m1").expect("deleted");
    assert!(k.collect(43_000, &[]).is_empty());
    assert!(k.collect(55_000, &[]).is_empty());
}

#[test]
fn a_node_with_no_plugins_and_an_idle_store_lists_nothing_and_asks_for_nothing() {
    let r = rig();
    let k = kind(&r);
    let before = r.store.meter().count(oss_blob::S3Op::Get);
    assert!(k.collect(25_000, &[]).is_empty());
    assert!(r.store.meter().count(oss_blob::S3Op::Get) - before <= 1);
}

/// A plugin whose `rest` point registers a job through the host, as a real
/// one would: the grant, the backend chain and the sink all in the path.
struct Registers(Arc<Mon>);

impl NativeInstance for Registers {
    fn manifest(&self) -> Vec<u8> {
        MANIFEST.as_bytes().to_vec()
    }

    fn call(&self, point: &str, input: &[u8], max_out: usize) -> Result<Vec<u8>, CallError> {
        self.0.call(point, input, max_out)
    }

    fn call_host(
        &self,
        point: &str,
        input: &[u8],
        max_out: usize,
        host: &dyn oss_ext::host::Host,
    ) -> Result<Vec<u8>, CallError> {
        if point != "rest" {
            return self.call(point, input, max_out);
        }
        let put = oss_ext::schedule::encode_put("monitor", "from-host", 60);
        host.call("schedule.put", &put, 0)
            .map_err(|_| CallError::trap("put refused"))?;
        let got = host
            .call(
                "schedule.get",
                &oss_ext::schedule::encode_key("monitor", "from-host"),
                16,
            )
            .map_err(|_| CallError::trap("get refused"))?;
        Ok(got)
    }
}

#[test]
fn a_plugin_registers_a_job_through_the_host_it_was_given() {
    use oss_ext::schedule::{ScheduleBackend, decode_interval};
    let mon = Arc::new(Mon::default());
    let linked: HashMap<String, Arc<dyn NativeInstance>> = HashMap::from([(
        "mon".to_owned(),
        Arc::new(Registers(Arc::clone(&mon))) as Arc<dyn NativeInstance>,
    )]);
    let granted =
        r#"{"plugins":[{"id":"mon","tier":"native","name":"mon","grants":["schedule"]}]}"#;
    let bus = Bus::default();
    let store: Arc<dyn BlobStore> = Arc::new(Emulator::new(64 << 20, 1));
    let sink = Arc::new(PluginSchedules::new(Arc::clone(&store), "d/", bus.clone()));
    let backend: Arc<dyn oss_ext::host::Backend> = Arc::new(ScheduleBackend::new(
        sink,
        Arc::new(oss_ext::host::NoBackend),
    ));
    let registry = Arc::new(Registry::load_with(
        &Policy::parse(granted).expect("policy"),
        &linked,
        &[],
        &backend,
    ));
    bus.set_registry(Arc::clone(&registry));
    let answer = registry.plugins()[0]
        .call("acme", "rest", b"", 16, || 0)
        .expect("the plugin registered and read its job");
    assert_eq!(decode_interval(&answer).expect("period"), 60);
    // The job is in the store the loop reads.
    let jobs = PluginJobStore::new(store, "d/", "p-mon-monitor").expect("store");
    assert_eq!(jobs.get("acme", "from-host").expect("read"), Some(60));
}

fn kind_on(r: &Rig, node: &str, discovery: Discovery) -> PluginJobKind {
    let plugin = Arc::clone(&r.registry.plugins()[0]);
    let store = r.sink.store("mon", "monitor").expect("declared");
    PluginJobKind::new(plugin, "monitor", store, (10, discovery), node, || 0)
}

/// `shard` discovery: a node lists the tenants of the registry shards it is
/// one of the two claimers of, and the nodes together list them all.
#[test]
fn shard_discovery_reads_only_the_shards_a_node_owns_and_every_shard_is_owned() {
    let r = rig();
    // Tenants enough to land in many registry shards; no manifest limit
    // applies below two jobs a tenant.
    let tenants: Vec<String> = (0..60).map(|i| format!("tenant-{i}")).collect();
    for t in &tenants {
        r.sink.put(&who("mon", t), "monitor", "m", 10).expect("put");
    }
    let nodes: Vec<String> = (0..16).map(|i| format!("node-{i:03}")).collect();
    let live: Vec<&str> = nodes.iter().map(String::as_str).collect();
    let listed = |node: &str, discovery: Discovery| -> Vec<String> {
        let k = kind_on(&r, node, discovery);
        k.collect(25_000, &live);
        let mut due: Vec<String> = k
            .collect(31_000, &live)
            .iter()
            .map(|d| k.tenant(d))
            .collect();
        due.sort();
        due
    };
    let all = listed("node-000", Discovery::Tenant);
    assert_eq!(all.len(), 60);
    let mine = listed("node-000", Discovery::Shard);
    assert!(mine.len() < all.len(), "{} of {}", mine.len(), all.len());
    let mut union: Vec<String> = nodes
        .iter()
        .flat_map(|n| listed(n, Discovery::Shard))
        .collect();
    union.sort();
    union.dedup();
    assert_eq!(union, all, "no tenant is left unread");
    // With no live list a shard-placement node reads everything, as the loop
    // does before it knows the fleet.
    let k = kind_on(&r, "node-000", Discovery::Shard);
    k.collect(25_000, &[]);
    assert_eq!(k.collect(31_000, &[]).len(), 60);
}

/// The cluster's placement overrides a kind's declared discovery, and fewer
/// claimers list fewer shards without leaving one unread.
#[test]
fn the_cluster_policy_overrides_discovery_and_one_claimer_lists_each_shard_once() {
    let r = rig();
    for i in 0..60 {
        r.sink
            .put(&who("mon", &format!("tenant-{i}")), "monitor", "m", 10)
            .expect("put");
    }
    let nodes: Vec<String> = (0..16).map(|i| format!("node-{i:03}")).collect();
    let live: Vec<&str> = nodes.iter().map(String::as_str).collect();
    let listed = |node: &str, discovery: Discovery, policy: (Option<bool>, usize)| -> usize {
        let k = kind_on(&r, node, discovery).with_policy(policy.0, policy.1);
        k.collect(25_000, &live);
        k.collect(31_000, &live).len()
    };
    // `tenant` placement reads everything though the kind declared shards.
    assert_eq!(listed("node-000", Discovery::Shard, (Some(false), 2)), 60);
    // `shard` placement narrows a kind that declared tenants.
    assert_eq!(
        listed("node-000", Discovery::Tenant, (Some(true), 2)),
        listed("node-000", Discovery::Shard, (None, 2)),
        "the override lists what a declared shard kind lists"
    );
    assert!(listed("node-000", Discovery::Tenant, (Some(true), 2)) < 60);
    // `manifest` keeps what the kind declared.
    assert_eq!(listed("node-000", Discovery::Tenant, (None, 2)), 60);
    assert!(listed("node-000", Discovery::Shard, (None, 2)) < 60);
    // One claimer: every tenant is listed exactly once across the fleet; two
    // claimers list each twice.
    let total = |claimers: usize| -> usize {
        nodes
            .iter()
            .map(|n| listed(n, Discovery::Shard, (None, claimers)))
            .sum()
    };
    assert_eq!(total(1), 60);
    assert_eq!(total(2), 120);
    // Out-of-range counts are clamped, never zero.
    assert_eq!(total(0), 60);
}

/// A fleet of sixteen nodes in `shard` placement over one store: one slot of
/// sixty jobs runs each job exactly once, with two claimers or one, and with
/// one node gone from the fleet's view the second claimer still runs its jobs.
#[test]
fn a_fleet_in_shard_placement_runs_every_job_once_per_slot() {
    let r = rig();
    for i in 0..60 {
        r.sink
            .put(&who("mon", &format!("tenant-{i}")), "monitor", "m", 10)
            .expect("put");
    }
    let nodes: Vec<String> = (0..16).map(|i| format!("node-{i:03}")).collect();
    let run_slot = |claimers: usize, gone: Option<&str>, (first, second): (i64, i64)| -> usize {
        let live: Vec<&str> = nodes
            .iter()
            .map(String::as_str)
            .filter(|n| Some(*n) != gone)
            .collect();
        let kinds: Vec<PluginJobKind> = live
            .iter()
            .map(|n| kind_on(&r, n, Discovery::Shard).with_policy(None, claimers))
            .collect();
        for k in &kinds {
            k.collect(first, &live);
        }
        let before = calls(&r).len();
        for k in &kinds {
            for due in k.collect(second, &live) {
                k.execute(&due, second);
            }
        }
        calls(&r).len() - before
    };
    assert_eq!(run_slot(2, None, (25_000, 31_000)), 60);
    assert_eq!(run_slot(1, None, (35_000, 41_000)), 60);
    // A node absent from the fleet's view: the live list hands its shards to
    // the other nodes, so the slot still runs.
    assert_eq!(run_slot(2, Some("node-003"), (45_000, 51_000)), 60);
}

/// With one claimer, a node that takes a shard over after its claimer left the
/// fleet's view has never seen those jobs: its first listing only remembers
/// their slot, so that slot is skipped and the next one runs. With two
/// claimers the second already holds the marks and no slot is skipped.
#[test]
fn a_takeover_skips_one_slot_with_one_claimer_and_none_with_two() {
    let r = rig();
    for i in 0..60 {
        r.sink
            .put(&who("mon", &format!("tenant-{i}")), "monitor", "m", 10)
            .expect("put");
    }
    let nodes: Vec<String> = (0..16).map(|i| format!("node-{i:03}")).collect();
    let all: Vec<&str> = nodes.iter().map(String::as_str).collect();
    let rest: Vec<&str> = all.iter().copied().filter(|n| *n != "node-003").collect();
    for (claimers, skipped) in [(1usize, true), (2, false)] {
        // The fleet lists a slot with every node present, then node-003 leaves
        // the view: the nodes that were not already listing its shards start.
        let kinds: Vec<(&str, PluginJobKind)> = rest
            .iter()
            .map(|n| {
                (
                    *n,
                    kind_on(&r, n, Discovery::Shard).with_policy(None, claimers),
                )
            })
            .collect();
        let base = i64::try_from(claimers).expect("small") * 100_000;
        for (n, k) in &kinds {
            // Each node saw the full fleet's view before node-003 left.
            let view: &[&str] = if all.contains(n) { &all } else { &rest };
            k.collect(base + 25_000, view);
        }
        let ran = |at: i64, k: &PluginJobKind| -> usize {
            let due = k.collect(at, &rest);
            for d in &due {
                k.execute(d, at);
            }
            due.len()
        };
        let before = calls(&r).len();
        for (_, k) in &kinds {
            ran(base + 31_000, k);
        }
        let lost = 60 - calls(&r).len().saturating_sub(before).min(60);
        assert_eq!(
            lost > 0,
            skipped,
            "{claimers} claimers: {lost} jobs skipped"
        );
        // The slot after runs everything.
        let before = calls(&r).len();
        for (_, k) in &kinds {
            ran(base + 41_000, k);
        }
        assert_eq!(calls(&r).len() - before, 60, "{claimers} claimers");
    }
}
