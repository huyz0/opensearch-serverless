//! docs/specs/ism AC-23: a policy whose transition waits on `min_doc_count`
//! moves an index on once its writers' commits hold that many documents, in
//! a booted cluster, with no poll of the index.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use std::time::Duration;

use suite_rig::{Cluster, wait_for};

const TTL_MS: u64 = 3_000;

const POLICY: &str = r#"{"policy":{"description":"count","default_state":"small","states":[
    {"name":"small","actions":[],"transitions":[{"state_name":"big","conditions":{"min_doc_count":5}}]},
    {"name":"big","actions":[],"transitions":[]}]}}"#;

fn started() -> Cluster {
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    for id in ["n1", "n2", "n3"] {
        cluster.add(id);
    }
    wait_for("every node sees three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    std::thread::sleep(Duration::from_millis(TTL_MS));
    cluster
}

fn state_of(cluster: &Cluster, slot: usize) -> String {
    let r = cluster.call(slot, "GET", "/_plugins/_ism/explain/logs", None);
    let text = r.text();
    if text.contains(r#""name":"big""#) {
        "big".to_owned()
    } else if text.contains(r#""name":"small""#) {
        "small".to_owned()
    } else {
        String::new()
    }
}

fn write(cluster: &Cluster, from: u32, to: u32) {
    let mut body = String::new();
    for id in from..to {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"logs\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id}}}\n"
        ));
    }
    let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
    assert!(
        r.status == 200 && r.text().contains("\"errors\":false"),
        "{}",
        r.text()
    );
}

#[test]
fn an_index_moves_on_when_its_commits_hold_the_count_its_transition_waits_on() {
    let cluster = started();
    let made = cluster.call(
        0,
        "PUT",
        "/logs",
        Some(r#"{"settings":{"index":{"number_of_shards":2}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    let put = cluster.call(0, "PUT", "/_plugins/_ism/policies/p", Some(POLICY));
    assert_eq!(put.status, 201, "{}", put.text());
    let added = cluster.call(
        0,
        "POST",
        "/_plugins/_ism/add/logs",
        Some(r#"{"policy_id":"p"}"#),
    );
    assert_eq!(added.status, 200, "{}", added.text());
    wait_for("the index enters its first state", 60, || {
        state_of(&cluster, 0) == "small"
    });
    // Two documents are short of five: the index stays.
    write(&cluster, 0, 2);
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(state_of(&cluster, 0), "small");
    // Enough documents together: a writer's commit reaches its threshold, the
    // owner verifies the whole count and the index moves on without waiting
    // out a poll.
    write(&cluster, 2, 12);
    let end = std::time::Instant::now() + Duration::from_secs(60);
    while state_of(&cluster, 0) != "big" && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(250));
    }
    let explained = cluster
        .call(0, "GET", "/_plugins/_ism/explain/logs", None)
        .text();
    assert_eq!(state_of(&cluster, 0), "big", "{explained}");
}

#[test]
fn the_owner_dying_mid_wait_leaves_the_next_owner_to_move_the_index_on() {
    let mut cluster = started();
    let made = cluster.call(
        0,
        "PUT",
        "/logs",
        Some(r#"{"settings":{"index":{"number_of_shards":2}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    assert_eq!(
        cluster
            .call(0, "PUT", "/_plugins/_ism/policies/p", Some(POLICY))
            .status,
        201
    );
    let added = cluster.call(
        0,
        "POST",
        "/_plugins/_ism/add/logs",
        Some(r#"{"policy_id":"p"}"#),
    );
    assert_eq!(added.status, 200, "{}", added.text());
    wait_for("the index enters its first state", 60, || {
        state_of(&cluster, 0) == "small"
    });
    write(&cluster, 0, 2);
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(state_of(&cluster, 0), "small");
    // The node that owns the index's runs is killed while it waits.
    let owner = cluster.ism_owner_slot("logs").expect("an owner");
    cluster.kill(owner);
    let survivor = cluster.live()[0];
    wait_for("the survivors see two nodes", 60, || {
        cluster.live().iter().all(|s| cluster.nodes_seen(*s) == 2)
    });
    let body = {
        let mut b = String::new();
        for id in 2..12u32 {
            b.push_str(&format!(
                "{{\"index\":{{\"_index\":\"logs\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id}}}\n"
            ));
        }
        b
    };
    let end = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let r = cluster.call(survivor, "POST", "/_bulk?refresh=true", Some(&body));
        if r.status == 200 && r.text().contains("\"errors\":false") {
            break;
        }
        assert!(std::time::Instant::now() < end, "{}", r.text());
        std::thread::sleep(Duration::from_millis(500));
    }
    let end = std::time::Instant::now() + Duration::from_secs(240);
    while state_of(&cluster, survivor) != "big" && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(500));
    }
    let explained = cluster
        .call(survivor, "GET", "/_plugins/_ism/explain/logs", None)
        .text();
    assert_eq!(state_of(&cluster, survivor), "big", "{explained}");
}

#[test]
fn a_writer_dying_mid_wait_leaves_its_successor_to_report_the_count() {
    let mut cluster = started();
    let made = cluster.call(
        0,
        "PUT",
        "/logs",
        Some(r#"{"settings":{"index":{"number_of_shards":2}},"mappings":{"properties":{"n":{"type":"integer"}}}}"#),
    );
    assert_eq!(made.status, 200, "{}", made.text());
    assert_eq!(
        cluster
            .call(0, "PUT", "/_plugins/_ism/policies/p", Some(POLICY))
            .status,
        201
    );
    let added = cluster.call(
        0,
        "POST",
        "/_plugins/_ism/add/logs",
        Some(r#"{"policy_id":"p"}"#),
    );
    assert_eq!(added.status, 200, "{}", added.text());
    wait_for("the index enters its first state", 60, || {
        state_of(&cluster, 0) == "small"
    });
    write(&cluster, 0, 2);
    std::thread::sleep(Duration::from_secs(8));
    assert_eq!(state_of(&cluster, 0), "small");
    // The node that writes shard 0 and is not the run owner is killed while
    // the index waits.
    let runs = cluster.ism_owner_slot("logs").expect("an owner");
    let writer = (0..3)
        .find(|s| *s != runs && Some(*s) == cluster.owner_slot("logs", 0))
        .or_else(|| (0..3).find(|s| *s != runs))
        .expect("a node that does not own the runs");
    cluster.kill(writer);
    let survivor = cluster.live()[0];
    wait_for("the survivors see two nodes", 60, || {
        cluster.live().iter().all(|s| cluster.nodes_seen(*s) == 2)
    });
    let body = {
        let mut b = String::new();
        for id in 2..12u32 {
            b.push_str(&format!(
                "{{\"index\":{{\"_index\":\"logs\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id}}}\n"
            ));
        }
        b
    };
    let end = std::time::Instant::now() + Duration::from_secs(60);
    loop {
        let r = cluster.call(survivor, "POST", "/_bulk?refresh=true", Some(&body));
        if r.status == 200 && r.text().contains("\"errors\":false") {
            break;
        }
        assert!(std::time::Instant::now() < end, "{}", r.text());
        std::thread::sleep(Duration::from_millis(500));
    }
    let end = std::time::Instant::now() + Duration::from_secs(240);
    while state_of(&cluster, survivor) != "big" && std::time::Instant::now() < end {
        std::thread::sleep(Duration::from_millis(500));
    }
    let explained = cluster
        .call(survivor, "GET", "/_plugins/_ism/explain/logs", None)
        .text();
    assert_eq!(state_of(&cluster, survivor), "big", "{explained}");
}
