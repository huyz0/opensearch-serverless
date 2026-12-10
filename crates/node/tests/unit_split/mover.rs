//! docs/specs/unit-split-mover AC-3 to AC-5 and AC-7, and
//! docs/specs/unit-split-trigger AC-4: splits asked for through REST.

use std::sync::atomic::Ordering;

use oss_blob::S3Op;
use oss_testkit::budget;

use super::suite_rig::{self, Cluster, wait_for};
use super::{
    Writes, allow_splits, assert_all_once, bulk, bulk_same, create, gets, layout_of, put_settings,
    shared_store,
};

#[test]
fn a_split_under_writes_keeps_every_acknowledged_document_once_in_the_half_its_routing_names() {
    split_under_writes(true);
}

#[test]
fn a_split_under_writes_with_node_packs_off_publishes_its_halves_too() {
    // Packs off: every publish shares one node-wide gate.
    split_under_writes(false);
}

fn split_under_writes(packs: bool) {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.set("OSS_NODE_PACKS", &packs.to_string());
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    create(&cluster, 0, "sp");
    allow_splits(&cluster, 0);
    assert!(bulk(&cluster, 0, "sp", 0..200), "the first writes");
    let writes = Writes::new();
    let answer = std::thread::scope(|s| {
        s.spawn(|| writes.run(&cluster, 0, "sp", 1_000));
        // Writes land on both sides of the split's first read.
        wait_for("writes run", 30, || writes.acked().len() >= 30);
        let answer = cluster.call(0, "POST", "/_serverless/split/sp/0", None);
        // And after it: the old layout's writes go to the halves.
        let at = writes.acked().len();
        wait_for("writes after the split", 30, || {
            writes.acked().len() >= at + 30
        });
        writes.stop.store(true, Ordering::Relaxed);
        answer
    });
    let text = answer.text();
    assert_eq!(answer.status, 200, "{text}");
    assert!(text.contains("\"retired\":0"), "{text}");
    // Writes landed past the build's commit: the tail was replayed.
    assert!(!text.contains("\"tail_records\":0"), "{text}");
    let store = shared_store(&cluster);
    let layout = layout_of(&store, "sp");
    assert!(
        layout.units().iter().all(|u| u.id != 0) && layout.units().len() == 2,
        "unit 0 is retired: {layout:?}"
    );
    assert!(layout.pending().is_none());
    // The writes routed by the old layout went to the halves: none failed.
    let refused = writes.refused.lock().expect("refused").clone();
    assert!(refused.is_empty(), "bulks from {refused:?} were refused");
    let mut acked: Vec<u32> = (0..200).collect();
    acked.extend(writes.acked());
    let refreshed = cluster.call(0, "POST", "/sp/_refresh", None);
    assert_eq!(refreshed.status, 200, "{}", refreshed.text());
    wait_for("the search plans from the split layout", 30, || {
        let count = cluster.call(0, "GET", "/sp/_count", None).text();
        count.contains("\"total\":2") && count.contains(&format!("\"count\":{}", acked.len()))
    });
    assert_all_once(&cluster, 0, "sp", &layout, &acked);
}

/// Two nodes behind freezers, an adaptive index `sp` with `first` written,
/// and the slots of unit 0's owner and of the other node.
fn two_with_owner(divisor: u32, first: u32) -> (Cluster, usize, usize) {
    let mut cluster = Cluster::new(3_000, divisor, false).expect("emulated");
    for id in ["n1", "n2"] {
        cluster.add_behind(id);
    }
    wait_for("both nodes see two", 30, || {
        (0..2).all(|s| cluster.nodes_seen(s) == 2)
    });
    create(&cluster, 0, "sp");
    allow_splits(&cluster, 0);
    assert!(bulk(&cluster, 0, "sp", 0..first), "the first writes");
    let owner = cluster.owner_slot("sp", 0).expect("unit 0 has an owner");
    (cluster, owner, 1 - owner)
}

/// The answer to a split of unit 0 through `slot`; none when the
/// connection closed without one, as a stalled node's may.
fn split_answer(cluster: &Cluster, slot: usize) -> Option<suite_rig::Reply> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        cluster.call(slot, "POST", "/_serverless/split/sp/0", None)
    }))
    .ok()
}

/// Writes `ids` through `slot` until every item is acknowledged, or 60 s.
fn bulk_until_acked(cluster: &Cluster, slot: usize, ids: std::ops::Range<u32>) {
    let started = std::time::Instant::now();
    while !bulk(cluster, slot, "sp", ids.clone()) {
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "{ids:?} never acknowledged through slot {slot}"
        );
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Waits until `slot` counts at least `want` documents of `sp` over
/// `shards` units: a write whose answer a stall lost may have landed too.
fn counts(cluster: &Cluster, slot: usize, want: usize, shards: usize) {
    let started = std::time::Instant::now();
    loop {
        let _ = cluster.call(slot, "POST", "/sp/_refresh", None);
        let last = cluster.call(slot, "GET", "/sp/_count", None).text();
        let count: usize = last
            .split("\"count\":")
            .nth(1)
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        if count >= want && last.contains(&format!("\"total\":{shards}")) {
            return;
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(60),
            "never counted {want} over {shards}: {last}"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

#[test]
fn a_splitter_stalled_before_the_switch_loses_the_split_and_no_write() {
    // The Java's latency, unscaled: the reserve-to-switch window spans the
    // build, the tail and two publishes, hundreds of milliseconds.
    let (mut cluster, owner, other) = two_with_owner(1, 200);
    let store = shared_store(&cluster);
    let writes = Writes::new();
    let answer = std::thread::scope(|s| {
        s.spawn(|| writes.run(&cluster, other, "sp", 1_000));
        wait_for("writes run", 60, || writes.acked().len() >= 20);
        let split = s.spawn(|| split_answer(&cluster, owner));
        // The splitter stalls once its reservation lands, as a crashed or
        // paused process does.
        loop {
            if layout_of(&store, "sp").pending().is_some() {
                cluster.freeze(owner);
                break;
            }
            assert!(
                !split.is_finished(),
                "the split ended before it was seen pending"
            );
        }
        writes.stop.store(true, Ordering::Relaxed);
        let stalled = layout_of(&store, "sp");
        assert!(
            stalled.units().iter().any(|u| u.id == 0),
            "the switch landed before the stall: {stalled:?}"
        );
        // The other node takes unit 0 once the stalled lease lapses, and
        // drops the pending split as it opens it.
        bulk_until_acked(&cluster, other, 5_000..5_010);
        assert_eq!(cluster.owner_slot("sp", 0), Some(other));
        let after = layout_of(&store, "sp");
        assert!(after.pending().is_none(), "the pending split was dropped");
        cluster.thaw(owner);
        split.join().expect("the split answers")
    });
    // The splitter, back, finds its split dropped: the switch does not land.
    if let Some(answer) = &answer {
        assert_ne!(answer.status, 200, "{}", answer.text());
    }
    let layout = layout_of(&store, "sp");
    assert_eq!(layout.units().len(), 1, "unit 0 is live: {layout:?}");
    assert!(layout.units().iter().any(|u| u.id == 0));
    cluster.kill(owner);
    let mut acked: Vec<u32> = (0..200).chain(5_000..5_010).collect();
    acked.extend(writes.acked());
    counts(&cluster, other, acked.len(), 1);
    assert_all_once(&cluster, other, "sp", &layout, &acked);
}

#[test]
fn a_splitter_stalled_after_the_switch_leaves_every_write_readable_from_the_halves() {
    let (mut cluster, owner, other) = two_with_owner(4, 200);
    let store = shared_store(&cluster);
    let writes = Writes::new();
    let answer = std::thread::scope(|s| {
        s.spawn(|| writes.run(&cluster, other, "sp", 1_000));
        wait_for("writes run", 60, || writes.acked().len() >= 20);
        let split = s.spawn(|| split_answer(&cluster, owner));
        // The splitter stalls once its switch lands, before or after it
        // lets unit 0 go.
        wait_for("the switch lands", 60, || {
            layout_of(&store, "sp").units().iter().all(|u| u.id != 0)
        });
        cluster.freeze(owner);
        writes.stop.store(true, Ordering::Relaxed);
        // The other node takes the halves from the stalled node's head and
        // log once its lease lapses.
        bulk_until_acked(&cluster, other, 5_000..5_010);
        cluster.thaw(owner);
        split.join().expect("the split answers")
    });
    let _ = answer;
    let layout = layout_of(&store, "sp");
    assert_eq!(layout.units().len(), 2, "{layout:?}");
    cluster.kill(owner);
    // A write whose answer the stall lost may have landed; every
    // acknowledged one is here, and nothing twice.
    let mut acked: Vec<u32> = (0..200).chain(5_000..5_010).collect();
    acked.extend(writes.acked());
    counts(&cluster, other, acked.len(), 2);
    assert_all_once(&cluster, other, "sp", &layout, &acked);
}

#[test]
fn a_quiet_split_costs_its_budget() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    create(&cluster, 0, "sp");
    assert!(bulk(&cluster, 0, "sp", 0..200), "the writes");
    // Off by default: refused, and nothing changes.
    let refused = cluster.call(0, "POST", "/_serverless/split/sp/0", None);
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("serverless.split.enabled"),
        "{}",
        refused.text()
    );
    let store = shared_store(&cluster);
    assert_eq!(layout_of(&store, "sp").units().len(), 1);
    allow_splits(&cluster, 0);
    // The node's own background reads (leases, membership, the cluster
    // register) land at a rate a slow runner stretches over the call: its
    // rate over two idle seconds, times the call's length, is taken off.
    let idle_from = (gets(&cluster), std::time::Instant::now());
    std::thread::sleep(std::time::Duration::from_secs(2));
    let ambient_per_sec =
        (gets(&cluster) - idle_from.0) as f64 / idle_from.1.elapsed().as_secs_f64();
    let began = std::time::Instant::now();
    let before = (
        gets(&cluster),
        cluster.sent(S3Op::Put),
        cluster.sent(S3Op::List),
    );
    let answer = cluster.call(0, "POST", "/_serverless/split/sp/0", None);
    let spent = (
        gets(&cluster) - before.0,
        cluster.sent(S3Op::Put) - before.1,
        cluster.sent(S3Op::List) - before.2,
    );
    let took = began.elapsed().as_secs_f64();
    assert_eq!(answer.status, 200, "{}", answer.text());
    let detail = answer.text();
    let ambient = (ambient_per_sec * took).ceil() as u64;
    // Rounded up, so the estimate never under-counts the background reads.
    budget::check("split.unit.gets", spent.0.saturating_sub(ambient), &detail);
    budget::check("split.unit.puts", spent.1, &detail);
    budget::check("split.unit.lists", spent.2, &detail);
}

#[test]
fn a_split_holding_writes_past_its_deadline_gives_way_and_loses_no_write() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    // The deadline comes from the node's poll of the cluster register.
    cluster.set("OSS_CLUSTER_SETTINGS_POLL_MS", "100");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    create(&cluster, 0, "sp");
    // A deadline no hold meets: the head read alone takes longer.
    put_settings(
        &cluster,
        0,
        r#"{"serverless.split.enabled":"true","serverless.split.hold_millis":"1"}"#,
    );
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(bulk(&cluster, 0, "sp", 0..200), "the first writes");
    let writes = Writes::new();
    let answer = std::thread::scope(|s| {
        s.spawn(|| writes.run(&cluster, 0, "sp", 1_000));
        wait_for("writes run", 30, || writes.acked().len() >= 30);
        let answer = cluster.call(0, "POST", "/_serverless/split/sp/0", None);
        let at = writes.acked().len();
        wait_for("writes after the split", 30, || {
            writes.acked().len() >= at + 30
        });
        writes.stop.store(true, Ordering::Relaxed);
        answer
    });
    let text = answer.text();
    assert_eq!(answer.status, 409, "{text}");
    assert!(text.contains("held its writes past 1 ms"), "{text}");
    let layout = layout_of(&shared_store(&cluster), "sp");
    assert_eq!(layout.units().len(), 1, "unit 0 is live: {layout:?}");
    assert!(layout.units().iter().any(|u| u.id == 0));
    assert!(layout.pending().is_none(), "the pending split was dropped");
    let mut acked: Vec<u32> = (0..200).collect();
    acked.extend(writes.acked());
    let refreshed = cluster.call(0, "POST", "/sp/_refresh", None);
    assert_eq!(refreshed.status, 200, "{}", refreshed.text());
    assert_all_once(&cluster, 0, "sp", &layout, &acked);
}

#[test]
fn a_split_asked_for_is_made_even_when_a_half_is_left_empty() {
    let mut cluster = Cluster::new(3_000, 4, false).expect("emulated");
    cluster.add("n1");
    wait_for("the node sees itself", 30, || cluster.nodes_seen(0) == 1);
    create(&cluster, 0, "sp");
    allow_splits(&cluster, 0);
    bulk_same(&cluster, "sp", 0..200);
    let answer = cluster.call(0, "POST", "/_serverless/split/sp/0", None);
    let text = answer.text();
    assert_eq!(answer.status, 200, "{text}");
    assert!(text.contains("\"docs\":0"), "one half is empty: {text}");
    assert_eq!(layout_of(&shared_store(&cluster), "sp").units().len(), 2);
}
