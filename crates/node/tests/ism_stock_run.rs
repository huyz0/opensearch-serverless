//! docs/specs/ism AC-13: the runner steps of the stock 3.10.0 recording
//! (`fixtures/stock-plugins/ism.json`, steps 57 to 66) replayed on a booted
//! cluster, where the runner runs: a policy that sets replicas, then waits for
//! a document, then sets the index read-only.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

#[path = "server/stock_diff.rs"]
mod stock_diff;
mod suite_rig;

use std::time::{Duration, Instant};

use serde_json::Value;

use stock_diff::{diff, fixture};
use suite_rig::Cluster;

const TTL_MS: u64 = 3_000;
const FIRST: usize = 57;
const LAST: usize = 66;

/// The target of a recorded step, its query written out.
fn target_of(req: &Value) -> String {
    let mut target = req["path"].as_str().expect("path").to_owned();
    if let Some(q) = req["query"].as_object() {
        let pairs: Vec<String> = q
            .iter()
            .map(|(k, v)| format!("{k}={}", v.as_str().unwrap_or_default().replace('*', "%2A")))
            .collect();
        target = format!("{target}?{}", pairs.join("&"));
    }
    target
}

/// Replays `step` against the cluster and lists what differs from the
/// recording. A step that reads the runner's progress is asked again until it
/// matches, as the recording waited on the plugin's own schedule.
fn replay(cluster: &Cluster, i: usize, step: &Value, wait: bool) -> Vec<String> {
    let req = &step["request"];
    let method = req["method"].as_str().expect("method");
    let target = target_of(req);
    // The recording creates the index with a replica count, which this node
    // refuses by design (a shard has one writer); it is sent without it.
    let mut sent = req.get("body").cloned();
    if let Some(settings) = sent.as_mut().and_then(|b| b["settings"].as_object_mut()) {
        settings.remove("number_of_replicas");
    }
    let body = sent.as_ref().map(Value::to_string);
    let want = &step["response"];
    let end = Instant::now()
        .checked_add(Duration::from_secs(if wait { 90 } else { 0 }))
        .expect("a deadline");
    loop {
        let got = cluster.call(0, method, &target, body.as_deref());
        let mut out = Vec::new();
        let want_status = want["status"].as_u64().unwrap_or(0);
        if u64::from(got.status) != want_status {
            out.push(format!(
                "step {i}: status wanted {want_status}, got {}",
                got.status
            ));
        }
        let got_body: Value = serde_json::from_slice(&got.body).unwrap_or(Value::Null);
        let mut d = Vec::new();
        diff(&want["body"], &got_body, "", &mut d);
        out.extend(d.into_iter().map(|x| format!("step {i}: {x}")));
        if out.is_empty() || Instant::now() >= end {
            return out;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

#[test]
fn the_stock_runner_steps_replay_on_a_booted_cluster() {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    for id in ["n1", "n2", "n3"] {
        cluster.add(id);
    }
    suite_rig::wait_for("every node sees three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    std::thread::sleep(Duration::from_millis(TTL_MS));
    let recording = fixture();
    let steps = recording["steps"].as_array().expect("steps");
    let mut found = Vec::new();
    for (i, step) in steps.iter().enumerate().take(LAST + 1).skip(FIRST) {
        // The steps that read what the runner has done so far.
        let wait = matches!(i, 61 | 62 | 64);
        found.extend(replay(&cluster, i, step, wait));
    }
    // The differences left: the create answer of the index route also names
    // `shards` (the gap of steps 25, 28 and 29), and the plugin's history is
    // off here until the cost of its writes is measured.
    assert_eq!(
        found,
        [
            "step 59: .shards: extra",
            "step 66: .defaults.plugins.index_state_management.history.enabled: wanted \"true\", got \"false\"",
        ],
        "{}",
        found.join("\n")
    );
}
