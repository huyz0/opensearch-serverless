//! docs/specs/cluster-state: `_cluster/state` answers stock's metrics from
//! the leases and the index descriptors, reads no shard, and reads the
//! descriptors only for the metrics that draw them.

#[path = "cluster_support/mod.rs"]
mod cluster_support;

use std::borrow::Cow;

use cluster_support::{BUF, Rig, get, index, rig, rig_with, sent};
use oss_blob::S3Op;
use oss_format::{AliasRecord, IndexRecord, NodeLease};
use oss_testkit::budget;
use serde_json::{Value, json};

fn body(r: &Rig, target: &str) -> Value {
    let reply = get(r, target);
    assert_eq!(reply.status, 200, "{target}: {}", reply.text());
    serde_json::from_str(&reply.text()).expect("json")
}

fn member(id: &str, zone: Option<&str>) -> NodeLease {
    let mut lease = NodeLease::new(id, &format!("{id}-e"), &format!("{id}:9300"), i64::MAX);
    lease.set_zone(zone.map(str::to_owned));
    lease
}

/// `logs-a` mapped, write-blocked and named by the alias `logs` and by a
/// hint the alias no longer backs; `logs-b` bare.
fn fleet(r: &Rig) {
    let mut record = IndexRecord::new("logs-a", "logs-a-uuid", 2);
    record.mapping = Some(Cow::Borrowed(r#"{"properties":{"a":{"type":"keyword"}}}"#));
    record.settings = br#"{"index":{"blocks":{"write":"true"},"refresh_interval":"5s"}}"#;
    record.aliased_by = vec![Cow::Borrowed("logs"), Cow::Borrowed("stale")];
    r.descriptors
        .create(&record, 1, &mut vec![0u8; BUF])
        .expect("created");
    index(r, "logs-b", 1);
    for alias in [
        AliasRecord::new("logs", &["logs-a"]),
        AliasRecord::new("stale", &["logs-b"]),
    ] {
        r.descriptors
            .create_alias(&alias, 1, &mut vec![0u8; BUF])
            .expect("alias");
    }
}

#[test]
fn the_metrics_that_hold_no_index_are_answered_without_a_request() {
    let r = rig();
    fleet(&r);
    *r.fake.members.lock().expect("lock") = vec![member("n1", Some("az1")), member("n2", None)];
    let (reply, asked) = sent(&r, || {
        get(
            &r,
            "/_cluster/state/version,master_node,cluster_manager_node,nodes,routing_nodes",
        )
    });
    assert_eq!(reply.status, 200, "{}", reply.text());
    assert!(asked.is_empty(), "{asked:?}");
    assert_eq!(
        serde_json::from_str::<Value>(&reply.text()).expect("json"),
        json!({
            "cluster_name": "test-cluster",
            "cluster_uuid": "_na_",
            "version": -1,
            "state_uuid": "_na_",
            "master_node": null,
            "cluster_manager_node": null,
            "nodes": {
                "n1": {"name": "n1", "ephemeral_id": "n1-e", "transport_address": "n1:9300",
                       "attributes": {"zone": "az1"}},
                "n2": {"name": "n2", "ephemeral_id": "n2-e", "transport_address": "n2:9300",
                       "attributes": {}},
            },
            "routing_nodes": {"unassigned": [], "nodes": {}},
        })
    );
    // A metric stock does not know is left out, as stock leaves it.
    let (reply, asked) = sent(&r, || get(&r, "/_cluster/state/nope"));
    assert_eq!(
        reply.text(),
        r#"{"cluster_name":"test-cluster","cluster_uuid":"_na_"}"#
    );
    assert!(asked.is_empty(), "{asked:?}");
}

#[test]
fn metadata_blocks_and_routing_come_from_the_descriptors() {
    let r = rig();
    fleet(&r);
    let (reply, asked) = sent(&r, || {
        get(&r, "/_cluster/state/metadata,blocks,routing_table/logs-a")
    });
    assert_eq!(reply.status, 200, "{}", reply.text());
    let state: Value = serde_json::from_str(&reply.text()).expect("json");
    let meta = &state["metadata"]["indices"]["logs-a"];
    assert_eq!(meta["state"], "open");
    assert_eq!(
        meta["mappings"],
        json!({"_doc": {"properties": {"a": {"type": "keyword"}}}})
    );
    // The stale hint is read and left out.
    assert_eq!(meta["aliases"], json!(["logs"]));
    assert_eq!(meta["settings"]["index"]["refresh_interval"], "5s");
    assert_eq!(meta["settings"]["index"]["number_of_shards"], "2");
    assert_eq!(
        state["blocks"],
        json!({"indices": {"logs-a": {"8": {
            "description": "index write (api)", "retryable": false, "levels": ["write"]
        }}}})
    );
    let shard = |n: u32| {
        json!([{"state": "STARTED", "primary": true, "node": null,
                "relocating_node": null, "shard": n, "index": "logs-a"}])
    };
    assert_eq!(
        state["routing_table"],
        json!({"indices": {"logs-a": {"shards": {"0": shard(0), "1": shard(1)}}}})
    );
    // The descriptor, and the two aliases its hints name.
    assert_eq!(asked, [(S3Op::Get, 3)], "{asked:?}");
    let flat = body(&r, "/_cluster/state/metadata/logs-b?flat_settings=true");
    let flat = &flat["metadata"]["indices"]["logs-b"];
    assert_eq!(flat["settings"]["index.number_of_shards"], "1");
    assert_eq!(flat["mappings"], json!({}));
    assert_eq!(flat["aliases"], json!([]));
}

#[test]
fn the_bare_form_reads_every_index_once_and_an_alias_once() {
    let r = rig();
    fleet(&r);
    let (reply, asked) = sent(&r, || get(&r, "/_cluster/state"));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let state: Value = serde_json::from_str(&reply.text()).expect("json");
    for key in [
        "version",
        "cluster_manager_node",
        "blocks",
        "nodes",
        "metadata",
        "routing_table",
        "routing_nodes",
    ] {
        assert!(state.get(key).is_some(), "{key}: {state}");
    }
    let names: Vec<&String> = state["metadata"]["indices"]
        .as_object()
        .expect("indices")
        .keys()
        .collect();
    assert_eq!(names, ["logs-a", "logs-b"]);
    // One LIST of the names and a GET each name it matches, two indices and
    // two aliases, then a GET for each alias the indices' hints name: an
    // alias the pattern matched is read again for the index it names.
    assert_eq!(asked, [(S3Op::Get, 6), (S3Op::List, 1)], "{asked:?}");
    budget::check(
        "cluster_state.bare.requests",
        asked.iter().map(|(_, n)| n).sum(),
        "the bare form over two indices hinting two aliases",
    );
    // An alias stands for the indices it names.
    let via = body(&r, "/_cluster/state/routing_table/logs");
    let names: Vec<&String> = via["routing_table"]["indices"]
        .as_object()
        .expect("indices")
        .keys()
        .collect();
    assert_eq!(names, ["logs-a"]);
}

#[test]
fn what_cannot_be_answered_is_refused() {
    let r = rig();
    fleet(&r);
    for target in [
        "/_cluster/state?wait_for_metadata_version=3",
        "/_cluster/state/metadata?wait_for_timeout=1s",
        "/_cluster/state/metadata/l%3Fgs",
    ] {
        let (reply, asked) = sent(&r, || get(&r, target));
        assert_eq!(reply.status, 400, "{target}: {}", reply.text());
        assert!(asked.is_empty(), "{target}: {asked:?}");
    }
    // Stock skips a name it cannot find, unless told not to.
    let skipped = body(&r, "/_cluster/state/metadata/nope,logs-b");
    let names: Vec<&String> = skipped["metadata"]["indices"]
        .as_object()
        .expect("indices")
        .keys()
        .collect();
    assert_eq!(names, ["logs-b"]);
    assert_eq!(
        get(&r, "/_cluster/state/metadata/nope?ignore_unavailable=false").status,
        404
    );
}

#[test]
fn past_its_bounds_a_request_is_refused_and_reads_no_further() {
    let r = rig();
    for n in 0..50 {
        index(&r, &format!("wide-{n:02}"), 100);
    }
    // 5,000 shards is the bound itself.
    assert_eq!(get(&r, "/_cluster/state/routing_table/wide-*").status, 200);
    for n in 50..53 {
        index(&r, &format!("wide-{n:02}"), 100);
    }
    let (reply, asked) = sent(&r, || get(&r, "/_cluster/state/routing_table/wide-*"));
    assert_eq!(reply.status, 400, "{}", reply.text());
    assert!(reply.text().contains("too_many_shards"), "{}", reply.text());
    // The LIST and the 51 descriptors up to the one past the bound; the two
    // after it are not read.
    assert_eq!(asked, [(S3Op::Get, 51), (S3Op::List, 1)], "{asked:?}");
    budget::check(
        "cluster_state.refused.requests",
        asked.iter().map(|(_, n)| n).sum(),
        "a routing table refused at the 51st of 53 indices of 100 shards",
    );
    // Without the routing table the same indices answer.
    assert_eq!(get(&r, "/_cluster/state/metadata/wide-*").status, 200);
}

#[test]
fn an_answer_past_its_byte_bound_is_refused_rather_than_cut_short() {
    let r = rig_with(Some(4 << 10));
    let mut record = IndexRecord::new("big", "big-uuid", 1);
    let mapping = format!(r#"{{"_meta":{{"pad":"{}"}}}}"#, "x".repeat(8 << 10));
    record.mapping = Some(Cow::Owned(mapping));
    r.descriptors
        .create(&record, 1, &mut vec![0u8; BUF])
        .expect("created");
    index(&r, "small", 1);
    let refused = get(&r, "/_cluster/state/metadata/big");
    assert_eq!(refused.status, 400, "{}", refused.text());
    assert!(
        refused.text().contains("cluster_state_too_large"),
        "{}",
        refused.text()
    );
    assert_eq!(get(&r, "/_cluster/state/metadata/small").status, 200);
    assert_eq!(get(&r, "/_cluster/state/nodes/big").status, 200);
}

#[test]
fn access_state_reports_closed_metadata_and_cat() {
    let r = rig();
    let mut record = IndexRecord::new("logs-c", "logs-c-uuid", 1);
    record.settings = br#"{"index":{"serverless":{"closed":"true"}}}"#;
    r.descriptors.create(&record, 1, &mut vec![0; BUF]).unwrap();
    let state = body(&r, "/_cluster/state/metadata,blocks/logs-c");
    assert_eq!(state["metadata"]["indices"]["logs-c"]["state"], "close");
    assert_eq!(
        state["blocks"]["indices"]["logs-c"]["4"]["levels"],
        json!(["read", "write"])
    );
    let cat = body(&r, "/_cat/indices/logs-c?format=json&h=index,status");
    assert_eq!(cat, json!([{"index":"logs-c","status":"close"}]));
}

#[test]
fn access_state_resolve_filters_patterns_but_honors_explicit_names() {
    let r = rig();
    let mut record = IndexRecord::new("logs-c", "logs-c-uuid", 1);
    record.settings = br#"{"index":{"serverless":{"closed":"true"}}}"#;
    r.descriptors.create(&record, 1, &mut vec![0; BUF]).unwrap();
    let mut other = IndexRecord::new("logs-o", "logs-o-uuid", 1);
    other.settings = br#"{"index.serverless.closed":"false"}"#;
    r.descriptors.create(&other, 1, &mut vec![0; BUF]).unwrap();
    let open = body(&r, "/_resolve/index/logs*");
    assert_eq!(
        open["indices"],
        json!([{"name":"logs-o","attributes":["open"]}])
    );
    let closed = body(&r, "/_resolve/index/logs*?expand_wildcards=closed");
    assert_eq!(
        closed["indices"],
        json!([{"name":"logs-c","attributes":["closed"]}])
    );
    for path in [
        "/_resolve/index/logs*,logs-c",
        "/_resolve/index/logs*?expand_wildcards=all",
    ] {
        assert_eq!(body(&r, path)["indices"].as_array().unwrap().len(), 2);
    }
}
