//! docs/specs/node-cluster-suite: three real nodes on one store behind an
//! S3 front end with request latency (and on RustFS when `RUSTFS_BIN` is
//! set), through REST only.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use crate::suite_rig;

use std::time::Duration;

use suite_rig::{Cluster, wait_for};

mod adopt;
/// A lease lifetime short enough that a killed node is seen to go in seconds.
const TTL_MS: u64 = 3_000;
const SHARDS: u32 = 6;

/// A bulk body indexing `ids` of `index`.
fn bulk_body(index: &str, ids: std::ops::Range<u32>) -> String {
    let mut body = String::new();
    for id in ids {
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"{index}\",\"_id\":\"{id}\"}}}}\n{{\"n\":{id}}}\n"
        ));
    }
    body
}

/// Three started nodes that each see the other two, and have had a lease
/// lifetime to agree on who owns what.
fn started(mut cluster: Cluster) -> Cluster {
    for id in ["n1", "n2", "n3"] {
        cluster.add(id);
    }
    wait_for("every node sees three", 30, || {
        (0..3).all(|s| cluster.nodes_seen(s) == 3)
    });
    std::thread::sleep(Duration::from_millis(TTL_MS));
    cluster
}

fn create(cluster: &Cluster, slot: usize, index: &str) {
    let body = format!("{{\"settings\":{{\"index\":{{\"number_of_shards\":{SHARDS}}}}}}}");
    let made = cluster.call(slot, "PUT", &format!("/{index}"), Some(&body));
    assert_eq!(made.status, 200, "{}", made.text());
}

/// Indexes `ids` through the node in `slot` with `refresh=true`, until
/// every item is created or 60 s pass: a node whose view of the members is
/// a renewal behind may name the wrong owner, and the shard head refuses it.
fn bulk(cluster: &Cluster, slot: usize, index: &str, ids: std::ops::Range<u32>) {
    let body = bulk_body(index, ids);
    let started = std::time::Instant::now();
    loop {
        let r = cluster.call(slot, "POST", "/_bulk?refresh=true", Some(&body));
        let text = r.text();
        if r.status == 200 && text.contains("\"errors\":false") {
            return;
        }
        assert!(
            started.elapsed().as_secs() < 60,
            "the bulk never succeeded: {text}"
        );
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// The slots of the live nodes whose get finds `id`: a node that does not
/// hold the shard asks the one that does.
fn finders(cluster: &Cluster, index: &str, id: u32) -> Vec<usize> {
    cluster
        .live()
        .into_iter()
        .filter(|slot| {
            let r = cluster.call(*slot, "GET", &format!("/{index}/_doc/{id}"), None);
            r.status == 200 && r.text().contains("\"found\":true")
        })
        .collect()
}

/// A search from `slot` that every shard answered, retried while one did
/// not (#217, #218).
fn search_total(cluster: &Cluster, slot: usize, index: &str) -> u64 {
    let mut total = 0;
    wait_for("no search answered from every shard", 60, || {
        let r = cluster.call(
            slot,
            "POST",
            &format!("/{index}/_search"),
            Some(r#"{"query":{"match_all":{}},"size":0,"track_total_hits":true}"#),
        );
        let text = r.text();
        if r.status != 200 || !text.contains(&format!("\"successful\":{SHARDS}")) {
            eprintln!(
                "search via {slot}: {} {}",
                r.status,
                &text[..text.len().min(700)]
            );
            return false;
        }
        let (_, rest) = text.split_once("\"value\":").expect("a total");
        total = rest
            .chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
            .parse()
            .expect("a number");
        true
    });
    total
}

// AC-1 and AC-2
#[test]
fn a_bulk_through_any_node_lands_on_the_node_that_owns_each_shard() {
    let cluster = started(Cluster::new(TTL_MS, 4, false).expect("emulated"));
    create(&cluster, 0, "logs");
    for (slot, ids) in [(0, 0..20), (1, 20..40), (2, 40..60)] {
        bulk(&cluster, slot, "logs", ids);
    }
    for id in 0..60 {
        assert_eq!(finders(&cluster, "logs", id), [0, 1, 2], "doc {id}");
    }
}

// AC-3
#[test]
fn a_search_from_any_node_finds_every_document() {
    let cluster = started(Cluster::new(TTL_MS, 4, false).expect("emulated"));
    create(&cluster, 2, "logs");
    for (slot, ids) in [(2, 0..15), (0, 15..30), (1, 30..45)] {
        bulk(&cluster, slot, "logs", ids);
    }
    for slot in 0..3 {
        assert_eq!(search_total(&cluster, slot, "logs"), 45, "via node {slot}");
    }
}

/// Writes, kills the first node, and checks the others take its shards
/// with everything it wrote.
fn takeover(cluster: Cluster) {
    let mut cluster = started(cluster);
    create(&cluster, 0, "logs");
    for (slot, ids) in [(0, 0..20), (1, 20..40), (2, 40..60)] {
        bulk(&cluster, slot, "logs", ids);
    }
    cluster.kill(0);
    // Its lease is not released: the others drop it when it lapses.
    wait_for("the others never saw the first node go", 30, || {
        cluster.nodes_seen(1) == 2 && cluster.nodes_seen(2) == 2
    });
    // A write to every shard makes the new owner take it over.
    bulk(&cluster, 1, "logs", 100..160);
    bulk(&cluster, 2, "logs", 160..180);
    for id in (0..60).chain(100..180) {
        assert_eq!(finders(&cluster, "logs", id), [1, 2], "doc {id}");
    }
}

// AC-4
#[test]
fn the_others_take_over_a_killed_nodes_shards_with_its_documents() {
    takeover(Cluster::new(TTL_MS, 4, false).expect("emulated"));
}

// AC-5
#[test]
fn the_same_scenario_runs_on_rustfs() {
    let Some(cluster) = Cluster::new(TTL_MS, 1, true) else {
        eprintln!("skipped: set RUSTFS_BIN to a RustFS binary to run this test");
        return;
    };
    takeover(cluster);
}

/// The node's `page_cache` counters from `_nodes/stats`.
fn page_cache_stats(cluster: &Cluster, slot: usize) -> serde_json::Value {
    let r = cluster.call(slot, "GET", "/_nodes/_local/stats", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let v: serde_json::Value = serde_json::from_str(&r.text()).expect("JSON");
    let node = v["nodes"]
        .as_object()
        .and_then(|n| n.values().next())
        .cloned()
        .expect("one node");
    node["page_cache"].clone()
}

/// docs/specs/kept-page-cache AC-2, AC-3 and AC-4: a node that retires
/// saves its disk tier, and the same node started again on the same
/// directory reads it back and serves the same search from it without
/// fetching a page from the store. Started under another base, or with the
/// setting off, it starts empty.
#[test]
fn a_restarted_node_serves_a_search_from_the_tier_it_saved() {
    let root = std::env::temp_dir().join(format!("oss-kept-tier-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let mut cluster = Cluster::new(TTL_MS, 4, false).expect("emulated");
    // The documents are written by a node of their own, which publishes
    // them all as it retires: a bulk the writer splits into two commits
    // leaves the second staged, searched from the node that wrote it and
    // never read from the store, so the kept tier would not hold it.
    let writer = cluster.add("w1");
    let body = r#"{"settings":{"index":{"number_of_shards":1}}}"#;
    assert_eq!(cluster.call(writer, "PUT", "/kept", Some(body)).status, 200);
    let mut docs = String::new();
    for i in 0..3000 {
        docs.push_str(&format!(
            "{{\"index\":{{\"_id\":\"{i}\"}}}}\n{{\"n\":{i},\"msg\":\"word{} and more words to fill a page\"}}\n",
            i % 50
        ));
    }
    let r = cluster.call(writer, "POST", "/kept/_bulk?refresh=true", Some(&docs));
    assert_eq!(r.status, 200, "{}", r.text());
    cluster.retire(writer);
    cluster.set("OSS_PAGE_CACHE_DIR", &root.display().to_string());
    cluster.set("OSS_PAGE_CACHE_BYTES", "268435456");
    cluster.set("OSS_PAGE_CACHE_KEEP", "true");
    let slot = cluster.add("k1");
    let search = |cluster: &Cluster, slot: usize| {
        let q = r#"{"query":{"match":{"msg":"word7"}},"size":5,"sort":[{"n":"asc"}]}"#;
        let r = cluster.call(slot, "POST", "/kept/_search", Some(q));
        assert_eq!(r.status, 200, "{}", r.text());
        assert!(r.text().contains(r#""value":60"#), "{}", r.text());
    };
    let number = |v: &serde_json::Value, key: &str| v[key].as_u64().expect(key);
    search(&cluster, slot);
    let first = page_cache_stats(&cluster, slot);
    assert!(number(&first, "store_fetched_bytes") > 0, "{first}");
    assert_eq!(number(&first, "disk_kept_pages"), 0, "{first}");
    cluster.retire(slot);

    let slot = cluster.add("k1");
    let loaded = page_cache_stats(&cluster, slot);
    search(&cluster, slot);
    let again = page_cache_stats(&cluster, slot);
    assert!(number(&again, "disk_kept_pages") > 0, "{again}");
    assert!(number(&again, "disk_hits") > 0, "{again}");
    assert_eq!(number(&again, "disk_rejected_pages"), 0, "{again}");
    // Every page the search read was kept: none came from the store.
    assert_eq!(
        number(&again, "store_fetched_bytes"),
        number(&loaded, "store_fetched_bytes"),
        "the restarted node fetched pages: {loaded} then {again}"
    );
    cluster.retire(slot);

    // Saved again, but read under another base: not this tier's keys.
    cluster.set("OSS_BASE", "another-base/");
    let slot = cluster.add("k1");
    let other = page_cache_stats(&cluster, slot);
    assert_eq!(number(&other, "disk_kept_pages"), 0, "{other}");
    cluster.retire(slot);

    // The setting off: the tier is emptied, as it always was, so even a
    // later start with it on finds nothing to load.
    cluster.set("OSS_BASE", "");
    cluster.set("OSS_PAGE_CACHE_KEEP", "false");
    let slot = cluster.add("k1");
    assert_eq!(
        number(&page_cache_stats(&cluster, slot), "disk_kept_pages"),
        0
    );
    cluster.retire(slot);
    cluster.set("OSS_PAGE_CACHE_KEEP", "true");
    let slot = cluster.add("k1");
    assert_eq!(
        number(&page_cache_stats(&cluster, slot), "disk_kept_pages"),
        0
    );
    cluster.retire(slot);
    let _ = std::fs::remove_dir_all(&root);
}

/// docs/specs/index-migration: a subset migration whose target's shards
/// are spread over the three nodes, so the check before the cutover counts
/// most of them over the transport, and passes; the copies forwarded to
/// those nodes carry their run's generation (AC-6) and their versions.
#[test]
fn a_migration_counts_target_shards_held_by_other_nodes_and_cuts_over() {
    let cluster = migration_cluster();
    // A start on a node that does not hold the source is refused: it is
    // tried until the holder takes it.
    let start = r#"{"source":"src","target":"dst","query":{"term":{"tenant":"a"}}}"#;
    let slot = start_on_holder(&cluster, "spread", start);
    let record = ended(&cluster, slot, "spread");
    assert!(record.contains("\"phase\":\"cut_over\""), "{record}");
    let owners: std::collections::BTreeSet<usize> = (0..SHARDS)
        .filter_map(|s| cluster.owner_slot("dst", s))
        .collect();
    assert!(
        owners.iter().any(|o| *o != slot),
        "some target shard is held by another node: {owners:?}"
    );
    let r = cluster.call(slot, "POST", "/dst/_refresh", None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(search_total(&cluster, slot, "dst"), 20);
    // Each copy kept the version the subset rule gave it, the source's
    // sequence number plus one, on the shards other nodes hold too: a
    // forwarded copy is applied with its version, not the engine's own.
    let field = |index: &str, id: u32, key: &str| {
        let r = cluster.call(slot, "GET", &format!("/{index}/_doc/{id}"), None);
        assert_eq!(r.status, 200, "{index}/{id}: {}", r.text());
        let doc: serde_json::Value = serde_json::from_str(&r.text()).expect("json");
        doc[key].as_u64().expect(key)
    };
    for id in (0..40).step_by(2) {
        assert_eq!(
            field("dst", id, "_version"),
            field("src", id, "_seq_no") + 1,
            "document {id}"
        );
    }
}

/// docs/specs/index-migration AC-7: a resumed run pages the target shards
/// other nodes hold over the transport and deletes what the source no
/// longer holds in the subset. Its cancel and its signal are sent to a node
/// that does not run it.
#[test]
fn a_resumed_migration_sweeps_target_shards_held_by_other_nodes() {
    let cluster = migration_cluster();
    let start =
        r#"{"source":"src","target":"dst","query":{"term":{"tenant":"a"}},"wait_for_signal":"go"}"#;
    let slot = start_on_holder(&cluster, "again", start);
    wait_for("the run never caught up", 60, || {
        let r = cluster.call(slot, "GET", "/_serverless/migrations/again", None);
        r.text().contains("\"phase\":\"catching_up\"")
    });
    // Cancelled and later signalled from a node not running it: the
    // record takes the ask, and a nudge tells the run's node.
    let elsewhere = (0..3).find(|s| *s != slot).expect("another node");
    let r = cluster.call(
        elsewhere,
        "POST",
        "/_serverless/migrations/again/_cancel",
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let record = ended(&cluster, slot, "again");
    assert!(record.contains("\"phase\":\"cancelled\""), "{record}");
    let changes = concat!(
        "{\"delete\":{\"_index\":\"src\",\"_id\":\"0\"}}\n",
        "{\"delete\":{\"_index\":\"src\",\"_id\":\"2\"}}\n",
        "{\"index\":{\"_index\":\"src\",\"_id\":\"4\"}}\n{\"tenant\":\"b\"}\n",
    );
    let r = cluster.call(slot, "POST", "/_bulk?refresh=true", Some(changes));
    assert!(r.text().contains("\"errors\":false"), "{}", r.text());
    let r = cluster.call(slot, "POST", "/_serverless/migrations/again/_resume", None);
    assert_eq!(r.status, 200, "{}", r.text());
    wait_for("the resumed run never caught up", 60, || {
        let r = cluster.call(slot, "GET", "/_serverless/migrations/again", None);
        let text = r.text();
        assert!(!text.contains("\"phase\":\"failed\""), "{text}");
        text.contains("\"phase\":\"catching_up\"")
    });
    let r = cluster.call(
        elsewhere,
        "POST",
        "/_serverless/migrations/again/_signal/go",
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let record = ended(&cluster, slot, "again");
    assert!(record.contains("\"phase\":\"cut_over\""), "{record}");
    let r = cluster.call(slot, "POST", "/dst/_refresh", None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(search_total(&cluster, slot, "dst"), 17, "{record}");
    for id in [0, 2, 4] {
        let r = cluster.call(slot, "GET", &format!("/dst/_doc/{id}"), None);
        assert_eq!(r.status, 404, "{id} swept: {}", r.text());
    }
}

/// docs/specs/index-migration AC-7: the node running a migration is killed
/// while the run waits to fence; once its lease is gone the node that took
/// the source resumes the run, sweeps what the source deleted meanwhile,
/// and cuts over with the target holding exactly the source's subset.
#[test]
fn a_migration_whose_node_died_resumes_on_the_new_writer() {
    let mut cluster = migration_cluster();
    let start =
        r#"{"source":"src","target":"dst","query":{"term":{"tenant":"a"}},"wait_for_signal":"go"}"#;
    let slot = start_on_holder(&cluster, "died", start);
    wait_for("the run never caught up", 60, || {
        let r = cluster.call(slot, "GET", "/_serverless/migrations/died", None);
        r.text().contains("\"phase\":\"catching_up\"")
    });
    cluster.kill(slot);
    let other = (0..3).find(|s| *s != slot).expect("another node");
    wait_for("the others never saw the run's node go", 30, || {
        (0..3)
            .filter(|s| *s != slot)
            .all(|s| cluster.nodes_seen(s) == 2)
    });
    // Written while no run reads the source; the write makes a live node
    // take the source over.
    let changes = concat!(
        "{\"delete\":{\"_index\":\"src\",\"_id\":\"0\"}}\n",
        "{\"index\":{\"_index\":\"src\",\"_id\":\"41\"}}\n{\"tenant\":\"a\"}\n",
    );
    wait_for("the writes never landed", 60, || {
        let r = cluster.call(other, "POST", "/_bulk?refresh=true", Some(changes));
        r.status == 200 && r.text().contains("\"errors\":false")
    });
    let taker = cluster
        .owner_slot("src", 0)
        .filter(|s| *s != slot)
        .expect("a live node took the source");
    let mut last = String::new();
    wait_for("the run was never resumed", 60, || {
        let r = cluster.call(taker, "POST", "/_serverless/migrations/died/_resume", None);
        last = r.text();
        assert!(matches!(r.status, 200 | 409), "{last}");
        r.status == 200
    });
    wait_for("the resumed run never caught up", 60, || {
        let r = cluster.call(taker, "GET", "/_serverless/migrations/died", None);
        let text = r.text();
        assert!(!text.contains("\"phase\":\"failed\""), "{text}");
        text.contains("\"phase\":\"catching_up\"")
    });
    let r = cluster.call(
        taker,
        "POST",
        "/_serverless/migrations/died/_signal/go",
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    let record = ended(&cluster, taker, "died");
    assert!(record.contains("\"phase\":\"cut_over\""), "{record}");
    let r = cluster.call(taker, "POST", "/dst/_refresh", None);
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(search_total(&cluster, taker, "dst"), 20, "{record}");
    let r = cluster.call(taker, "GET", "/dst/_doc/0", None);
    assert_eq!(r.status, 404, "swept: {}", r.text());
    let r = cluster.call(taker, "GET", "/dst/_doc/41", None);
    assert_eq!(r.status, 200, "copied: {}", r.text());
}

/// Three nodes, a one-shard `src` of 40 documents (tenant a on even ids)
/// and an empty `dst` of [`SHARDS`] shards.
fn migration_cluster() -> Cluster {
    let cluster = started(Cluster::new(TTL_MS, 4, false).expect("emulated"));
    let mapping = |shards: u32| {
        format!(
            "{{\"settings\":{{\"index\":{{\"number_of_shards\":{shards}}}}},\
             \"mappings\":{{\"properties\":{{\"tenant\":{{\"type\":\"keyword\"}}}}}}}}"
        )
    };
    for (index, shards) in [("src", 1), ("dst", SHARDS)] {
        let made = cluster.call(0, "PUT", &format!("/{index}"), Some(&mapping(shards)));
        assert_eq!(made.status, 200, "{}", made.text());
    }
    let mut body = String::new();
    for id in 0..40 {
        let tenant = if id % 2 == 0 { "a" } else { "b" };
        body.push_str(&format!(
            "{{\"index\":{{\"_index\":\"src\",\"_id\":\"{id}\"}}}}\n{{\"tenant\":\"{tenant}\"}}\n"
        ));
    }
    wait_for("the source's bulk never succeeded", 60, || {
        let r = cluster.call(0, "POST", "/_bulk?refresh=true", Some(&body));
        r.status == 200 && r.text().contains("\"errors\":false")
    });
    cluster
}

/// Starts migration `id` with `start` on the node holding `src`, tried
/// until that node takes it; the node's slot.
fn start_on_holder(cluster: &Cluster, id: &str, start: &str) -> usize {
    wait_for("the migration never started", 60, || {
        let Some(slot) = cluster.owner_slot("src", 0) else {
            return false;
        };
        let r = cluster.call(
            slot,
            "POST",
            &format!("/_serverless/migrations/{id}"),
            Some(start),
        );
        assert_ne!(r.status, 409, "{}", r.text());
        r.status == 200
    });
    cluster.owner_slot("src", 0).expect("held")
}

/// The record of migration `id` once it ended, read on `slot`.
fn ended(cluster: &Cluster, slot: usize, id: &str) -> String {
    let mut record = String::new();
    wait_for("the migration never ended", 60, || {
        record = cluster
            .call(slot, "GET", &format!("/_serverless/migrations/{id}"), None)
            .text();
        ["cut_over", "failed", "cancelled"]
            .iter()
            .any(|p| record.contains(&format!("\"phase\":\"{p}\"")))
    });
    record
}
