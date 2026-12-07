//! docs/specs/alerting AC-7 and AC-8: a monitor runs once a slot across
//! nodes, and an idle tick makes no request.

use crate::alerting_routes::{BASE, call, monitor, rig};
use crate::support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use oss_blob::{BlobStore, S3Op};
use oss_node::ad_route::{Timing, WindowSearch};
use oss_node::alerting_route::AlertingService;
use oss_node::alerting_run::Scheduler;
use oss_rest::RestError;
use serde_json::{Value, json};

/// The period of the test monitor: five minutes.
const PERIOD: i64 = 5 * 60_000;

struct Counted(Arc<AtomicUsize>);

impl WindowSearch for Counted {
    fn search(&self, _: &[String], _: &Value) -> Result<Value, RestError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        Ok(json!({
            "took": 1, "timed_out": false,
            "_shards": {"total": 1, "successful": 1, "skipped": 0, "failed": 0},
            "hits": {"total": {"value": 4, "relation": "eq"}, "max_score": null, "hits": []},
        }))
    }
}

fn node(r: &crate::alerting_routes::Rig, name: &str, searches: &Arc<AtomicUsize>) -> Scheduler {
    let store = Arc::clone(&r.store) as Arc<dyn BlobStore>;
    let service =
        AlertingService::new(&store, "").with_search(Arc::new(Counted(Arc::clone(searches))));
    Scheduler::new(&store, "", service, name, 60_000, Timing::DEFAULT).expect("scheduler")
}

#[test]
fn a_monitor_runs_once_a_slot_across_three_nodes_and_an_idle_tick_is_free() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let r = rig();
    let (status, made) = call(&r, "POST", BASE, Some(&monitor("run", true)));
    assert_eq!(status, 201, "{made}");
    let id = made["_id"].as_str().expect("an id").to_owned();
    let searches = Arc::new(AtomicUsize::new(0));
    let nodes: Vec<Scheduler> = ["a", "b", "c"]
        .iter()
        .map(|n| node(&r, n, &searches))
        .collect();
    let live = ["a", "b", "c"];
    // Before the first slot has ended and the wait has passed, nothing runs.
    for n in &nodes {
        let report = n.tick(PERIOD + 6_999, &live).expect("tick");
        assert!(
            report.ran.is_empty() && report.lost.is_empty(),
            "{report:?}"
        );
    }
    assert_eq!(searches.load(Ordering::SeqCst), 0);
    // At slot 0's due time every node ticks; exactly one runs it.
    let now = PERIOD + Timing::DEFAULT.max_skew_ms + Timing::DEFAULT.visibility_lag_ms;
    let reports: Vec<_> = nodes
        .iter()
        .map(|n| n.tick(now, &live).expect("tick"))
        .collect();
    let ran: usize = reports.iter().map(|r| r.ran.len()).sum();
    assert_eq!(ran, 1, "{reports:?}");
    assert_eq!(searches.load(Ordering::SeqCst), 1);
    assert!(
        reports
            .iter()
            .filter(|r| !r.ran.is_empty() || !r.lost.is_empty())
            .count()
            <= 2,
        "only the top two nodes try the claim: {reports:?}"
    );
    let (_, alerts) = call(&r, "GET", &format!("{BASE}/alerts?monitorId={id}"), None);
    assert_eq!(alerts["totalAlerts"], 1, "{alerts}");
    // The same slot again, and a tick with nothing due, send no request.
    let meter = r.store.meter();
    let total = || S3Op::ALL.iter().map(|op| meter.count(*op)).sum::<u64>();
    let at = total();
    for n in &nodes {
        let report = n.tick(now + 1_000, &live).expect("tick");
        assert!(report.ran.is_empty() && !report.refreshed, "{report:?}");
    }
    assert_eq!(total(), at, "an idle tick sends no request");
    // The next slot runs once more.
    let next = now + PERIOD;
    let ran: usize = nodes
        .iter()
        .map(|n| n.tick(next, &live).expect("tick").ran.len())
        .sum();
    assert_eq!(ran, 1);
    assert_eq!(searches.load(Ordering::SeqCst), 2);
    oss_reader::painless_switch::set_native_compile(false);
}

// docs/specs/alerting-backup-claim AC-1, AC-2
#[test]
fn a_backup_claimer_waits_then_reads_and_writes_nothing() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let r = rig();
    let (status, made) = call(&r, "POST", BASE, Some(&monitor("run", true)));
    assert_eq!(status, 201, "{made}");
    let searches = Arc::new(AtomicUsize::new(0));
    let grace = 10_000;
    let nodes: Vec<Scheduler> = ["a", "b", "c"]
        .iter()
        .map(|n| node(&r, n, &searches).with_backup_grace(grace))
        .collect();
    let live = ["a", "b", "c"];
    // Every node refreshes before the slot is due.
    for n in &nodes {
        n.tick(PERIOD + 6_999, &live).expect("tick");
    }
    let now = PERIOD + Timing::DEFAULT.max_skew_ms + Timing::DEFAULT.visibility_lag_ms;
    let puts = || r.store.meter().count(S3Op::Put);
    let before = puts();
    let first: Vec<_> = nodes
        .iter()
        .map(|n| n.tick(now, &live).expect("tick"))
        .collect();
    assert_eq!(
        first.iter().map(|r| r.ran.len()).sum::<usize>(),
        1,
        "{first:?}"
    );
    assert!(
        first.iter().all(|r| r.lost.is_empty()),
        "a backup does not ask at the due time: {first:?}"
    );
    let primary_puts = puts() - before;
    // The backup asks after the grace: a read, and no write.
    let before = puts();
    let later: Vec<_> = nodes
        .iter()
        .map(|n| n.tick(now + grace, &live).expect("tick"))
        .collect();
    assert_eq!(
        later.iter().map(|r| r.lost.len()).sum::<usize>(),
        1,
        "{later:?}"
    );
    assert_eq!(
        later.iter().map(|r| r.ran.len()).sum::<usize>(),
        0,
        "{later:?}"
    );
    oss_testkit::budget::check(
        "alerting.backup_claim.puts",
        puts() - before,
        "the writes of a backup claimer whose primary claimed",
    );
    assert!(primary_puts >= 1);
}

#[test]
fn a_deployment_with_no_monitor_pays_one_read_a_refresh_and_never_the_shards() {
    let r = rig();
    let searches = Arc::new(AtomicUsize::new(0));
    let n = node(&r, "a", &searches);
    let meter = r.store.meter();
    let total = || S3Op::ALL.iter().map(|op| meter.count(*op)).sum::<u64>();
    let before = total();
    let report = n.tick(1_000, &["a"]).expect("tick");
    assert!(report.refreshed && report.ran.is_empty(), "{report:?}");
    assert_eq!(total() - before, 1, "the in-use marker alone");
    // The next refresh, a minute on, is one read again.
    let before = total();
    n.tick(61_000, &["a"]).expect("tick");
    assert_eq!(total() - before, 1);
    // Between refreshes nothing is read.
    let before = total();
    n.tick(62_000, &["a"]).expect("tick");
    assert_eq!(total(), before);
}

#[test]
fn a_cron_monitor_runs_once_at_each_match_across_nodes_and_never_backfills() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let r = rig();
    let mut body = monitor("cron", true);
    body["schedule"] = json!({"cron": {"expression": "30 6 * * *", "timezone": "UTC"}});
    let (status, made) = call(&r, "POST", BASE, Some(&body));
    assert_eq!(status, 201, "{made}");
    let searches = Arc::new(AtomicUsize::new(0));
    let nodes: Vec<Scheduler> = ["a", "b", "c"]
        .iter()
        .map(|n| node(&r, n, &searches))
        .collect();
    let live = ["a", "b", "c"];
    let day = 86_400_000_i64;
    let match_at = 6 * 3_600_000 + 30 * 60_000;
    let wait = Timing::DEFAULT.max_skew_ms + Timing::DEFAULT.visibility_lag_ms;
    let ran = |at: i64| -> usize {
        nodes
            .iter()
            .map(|n| n.tick(at, &live).expect("tick").ran.len())
            .sum()
    };
    // Midnight, then just short of the match plus the wait: nothing runs.
    assert_eq!(ran(1_000), 0);
    assert_eq!(ran(match_at + wait - 1), 0);
    assert_eq!(ran(match_at + wait), 1);
    assert_eq!(ran(match_at + wait + 1_000), 0, "a match runs once");
    assert_eq!(searches.load(Ordering::SeqCst), 1);
    // The next day's match runs once more.
    assert_eq!(ran(day + match_at + wait), 1);
    // Three days of nothing: one run when the nodes return, none for the days between.
    assert_eq!(ran(5 * day + match_at + wait), 1);
    assert_eq!(searches.load(Ordering::SeqCst), 3);
    oss_reader::painless_switch::set_native_compile(false);
}

/// docs/specs/job-framework AC-2, AC-5: a slot is listed once while it waits,
/// a refused one is listed again, and nothing is claimed until it runs.
#[test]
fn a_listed_slot_is_not_listed_again_and_claims_only_when_it_runs() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let r = rig();
    let (status, made) = call(&r, "POST", BASE, Some(&monitor("listed", true)));
    assert_eq!(status, 201, "{made}");
    let searches = Arc::new(AtomicUsize::new(0));
    let n = node(&r, "a", &searches);
    let live = ["a"];
    let now = PERIOD + Timing::DEFAULT.max_skew_ms + Timing::DEFAULT.visibility_lag_ms;
    let (_, first) = n.collect(now, &live).expect("collect");
    assert_eq!(first.len(), 1, "one monitor is due");
    let puts = r.store.meter().count(S3Op::Put);
    let (_, again) = n.collect(now + 1_000, &live).expect("collect");
    assert!(again.is_empty(), "a waiting slot is not listed twice");
    assert_eq!(
        r.store.meter().count(S3Op::Put),
        puts,
        "listing makes no claim"
    );
    // A refused item is released and listed again.
    n.release(&first[0]);
    let (_, relisted) = n.collect(now + 2_000, &live).expect("collect");
    assert_eq!(relisted.len(), 1);
    // Running it claims and searches once; a later pass lists nothing.
    let mut report = oss_node::alerting_run::TickReport::default();
    n.execute(&relisted[0], now + 2_000, &mut report);
    assert_eq!(report.ran.len(), 1, "{report:?}");
    assert_eq!(searches.load(Ordering::SeqCst), 1);
    assert!(
        n.collect(now + 3_000, &live).expect("collect").1.is_empty(),
        "the slot is claimed and run"
    );
}

// docs/specs/job-framework slice 9: in `shard` placement only the claimers of
// the monitor's registry shard read it, and the monitor still runs once a slot.
#[test]
fn shard_placement_has_only_the_shards_claimers_read_the_registry_and_run_the_slot_once() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let names: Vec<String> = (0..6).map(|i| format!("n{i}")).collect();
    let live: Vec<&str> = names.iter().map(String::as_str).collect();
    let refreshes = |by_shard: Option<bool>| {
        let r = rig();
        let (status, made) = call(&r, "POST", BASE, Some(&monitor("run", true)));
        assert_eq!(status, 201, "{made}");
        let searches = Arc::new(AtomicUsize::new(0));
        let nodes: Vec<Scheduler> = live
            .iter()
            .map(|n| node(&r, n, &searches).with_policy(by_shard, 2))
            .collect();
        let meter = r.store.meter();
        let total = || S3Op::ALL.iter().map(|op| meter.count(*op)).sum::<u64>();
        let reads: Vec<u64> = nodes
            .iter()
            .map(|n| {
                let before = total();
                n.tick(PERIOD + 6_999, &live).expect("tick");
                total() - before
            })
            .collect();
        let now = PERIOD + Timing::DEFAULT.max_skew_ms + Timing::DEFAULT.visibility_lag_ms;
        let reports: Vec<_> = nodes
            .iter()
            .map(|n| n.tick(now, &live).expect("tick"))
            .collect();
        let ran: Vec<usize> = reports
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.ran.is_empty())
            .map(|(i, _)| i)
            .collect();
        assert_eq!(ran.len(), 1, "{reports:?}");
        assert_eq!(searches.load(Ordering::SeqCst), 1);
        (reads, ran[0])
    };
    let (every, _) = refreshes(None);
    let (sharded, _) = refreshes(Some(true));
    let (all, mine): (u64, u64) = (every.iter().sum(), sharded.iter().sum());
    // Two claimers of six nodes read each shard: a third of the reads, plus the
    // monitor's own body for its claimers.
    assert!(mine * 5 < all * 2, "{sharded:?} against {every:?}");
}

// docs/specs/job-framework slice 9: when a claimer leaves and later returns
// the slot is still run exactly once, by whichever claimers the live list names.
#[test]
fn shard_placement_runs_each_slot_once_as_a_claimer_leaves_and_returns() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let names: Vec<String> = (0..6).map(|i| format!("n{i}")).collect();
    let all: Vec<&str> = names.iter().map(String::as_str).collect();
    let r = rig();
    let (status, made) = call(&r, "POST", BASE, Some(&monitor("run", true)));
    assert_eq!(status, 201, "{made}");
    let searches = Arc::new(AtomicUsize::new(0));
    let nodes: Vec<Scheduler> = all
        .iter()
        .map(|n| node(&r, n, &searches).with_policy(Some(true), 2))
        .collect();
    let lag = Timing::DEFAULT.max_skew_ms + Timing::DEFAULT.visibility_lag_ms;
    // One slot, ticked by the nodes in `live` at its due time and after the
    // backup grace; the indexes of the nodes that ran it.
    let slot = |n: i64, live: &[&str]| -> Vec<usize> {
        let at = PERIOD * n + lag;
        let mut ran = Vec::new();
        for when in [at, at + 20_000] {
            for (i, node) in nodes.iter().enumerate() {
                if live.contains(&names[i].as_str()) {
                    let report = node.tick(when, live).expect("tick");
                    if !report.ran.is_empty() {
                        ran.push(i);
                    }
                }
            }
        }
        ran
    };
    let first = slot(1, &all);
    assert_eq!(first.len(), 1, "{first:?}");
    // The node that ran it leaves: the others still run the next slot once.
    let without: Vec<&str> = all
        .iter()
        .copied()
        .filter(|n| *n != names[first[0]])
        .collect();
    let second = slot(2, &without);
    assert_eq!(second.len(), 1, "{second:?}");
    assert_ne!(second[0], first[0]);
    // It returns, and the slot after is run once again.
    let third = slot(3, &all);
    assert_eq!(third.len(), 1, "{third:?}");
}

// docs/specs/alerting-workflows AC-8
#[test]
fn an_enabled_workflow_runs_once_a_slot_and_records_its_chained_alert() {
    let _switch = support::PAINLESS.lock().unwrap_or_else(|e| e.into_inner());
    oss_reader::painless_switch::set_native_compile(true);
    let r = rig();
    let (status, made) = call(&r, "POST", BASE, Some(&monitor("delegate", false)));
    assert_eq!(status, 201, "{made}");
    let delegate = made["_id"].as_str().expect("an id").to_owned();
    let workflow = json!({
        "name": "wf", "enabled": true, "workflow_type": "composite",
        "schedule": {"period": {"interval": 5, "unit": "MINUTES"}},
        "inputs": [{"composite_input": {"sequence": {"delegates": [
            {"order": 1, "monitor_id": delegate}]}}}],
        "triggers": [{"chained_alert_trigger": {"id": "ct", "name": "ct", "severity": "1",
            "condition": {"script": {"source": format!("monitor[id={delegate}]"), "lang": "painless"}},
            "actions": []}}]
    });
    let (status, made) = call(&r, "POST", "/_plugins/_alerting/workflows", Some(&workflow));
    assert_eq!(status, 201, "{made}");
    let id = made["_id"].as_str().expect("an id").to_owned();
    let searches = Arc::new(AtomicUsize::new(0));
    let nodes: Vec<Scheduler> = ["a", "b", "c"]
        .iter()
        .map(|n| node(&r, n, &searches))
        .collect();
    let live = ["a", "b", "c"];
    let now = PERIOD + Timing::DEFAULT.max_skew_ms + Timing::DEFAULT.visibility_lag_ms;
    let ran: usize = nodes
        .iter()
        .map(|n| n.tick(now, &live).expect("tick").ran.len())
        .sum();
    assert_eq!(ran, 1);
    assert_eq!(searches.load(Ordering::SeqCst), 1);
    let (_, alerts) = call(
        &r,
        "GET",
        &format!("/_plugins/_alerting/monitors/alerts?workflowIds={id}"),
        None,
    );
    assert_eq!(alerts["totalAlerts"], 1, "{alerts}");
    assert_eq!(alerts["alerts"][0]["workflow_id"], id.as_str());
    oss_reader::painless_switch::set_native_compile(false);
}
