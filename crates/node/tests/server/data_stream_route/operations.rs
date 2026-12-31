use super::*;

fn modify(r: &Rig, actions: &str) -> support::Reply {
    call(
        r,
        "POST",
        "/_data_stream/_modify",
        Some(&format!(r#"{{"actions":[{actions}]}}"#)),
    )
}
const DROP: &str =
    r#"{"remove_backing_index":{"data_stream":"logs-a","index":".ds-logs-a-000001"}}"#;
const ADD: &str = r#"{"add_backing_index":{"data_stream":"logs-a","index":".ds-logs-a-000001"}}"#;

#[test]
fn stream_ops_detach_and_guard_write_index() {
    let r = rig();
    seeded(&r, "logs-a", 3);
    let names = || json(&call(&r, "GET", "/_data_stream/logs-a", None))["data_streams"][0].clone();
    let original = names();
    for bad in [
        DROP.replace("000001", "000003"),
        DROP.replace("logs-a-", "logs-b-"),
        DROP.replace("logs-a", "logs-b"),
        DROP.to_owned(),
    ] {
        let puts = r.store.meter().count(S3Op::Put);
        let outcome = modify(&r, &format!("{DROP},{bad}"));
        assert_eq!(outcome.status, 400, "{bad} {}", outcome.text());
        assert_eq!(puts, r.store.meter().count(S3Op::Put));
        assert_eq!(names(), original);
    }
    let lists = r.store.meter().count(S3Op::List);
    let deletes = r.store.meter().count(S3Op::Delete);
    let gets = r.store.meter().count(S3Op::Get);
    let puts = r.store.meter().count(S3Op::Put);
    let removed = modify(&r, DROP);
    assert_eq!(r.store.meter().count(S3Op::Get).saturating_sub(gets), 4);
    assert_eq!(r.store.meter().count(S3Op::Put).saturating_sub(puts), 3);
    assert_eq!(removed.status, 200, "{}", removed.text());
    assert_eq!(names()["indices"].as_array().unwrap().len(), 2);
    assert_eq!(names()["generation"], 3);
    assert!(index_record(&r, ".ds-logs-a-000001").is_some());
    let joined = modify(&r, ADD);
    assert_eq!(joined.status, 400, "{}", joined.text());
    assert_eq!(lists, r.store.meter().count(S3Op::List));
    assert_eq!(deletes, r.store.meter().count(S3Op::Delete));
    assert_eq!(names()["indices"].as_array().unwrap().len(), 2);
    assert_eq!(call(&r, "DELETE", "/.ds-logs-a-000003", None).status, 400);
}

#[test]
fn stream_ops_stats_walk_and_change_detection() {
    let r = rig();
    seeded(&r, "logs-a", 3);
    let path = "/_data_stream/logs-a/_stats?size=2";
    let before = total(&r);
    let first = call(&r, "GET", path, None);
    assert_eq!(first.status, 200, "{}", first.text());
    assert_eq!(total(&r).checked_sub(before), Some(5));
    let v = json(&first);
    assert_eq!(v["_shards"]["total"], 2);
    assert_eq!(v["total_store_size_bytes"], 0);
    assert_eq!(
        v["data_streams"][0]["maximum_timestamp"],
        serde_json::Value::Null
    );
    let next = format!("{path}&next_token={}", v["next_token"].as_str().unwrap());
    let last = json(&call(&r, "GET", &next, None));
    assert_eq!(last["_shards"]["total"], 1);
    assert!(last["next_token"].is_null());
    assert_eq!(modify(&r, DROP).status, 200);
    assert_eq!(call(&r, "GET", &next, None).status, 409);
}

#[test]
fn stream_ops_global_stats_and_invalid_inputs() {
    let r = rig();
    seeded(&r, "logs-a", 2);
    seeded(&r, "logs-b", 1);
    let before = total(&r);
    for query in ["size=0", "size=17", "next_token=broken"] {
        assert_eq!(
            call(&r, "GET", &format!("/_data_stream/_stats?{query}"), None).status,
            400
        );
    }
    for bad in ["", "{}", "{\"add_backing_index\":{}}"] {
        assert_eq!(modify(&r, bad).status, 400);
    }
    assert_eq!(total(&r), before);
    let root = "/_data_stream/_stats?size=1";
    let mut path = root.to_owned();
    let mut rows = Vec::new();
    for _ in 0..12 {
        let before = total(&r);
        let reply = call(&r, "GET", &path, None);
        assert_eq!(reply.status, 200, "{}", reply.text());
        assert!(total(&r).saturating_sub(before) <= 4);
        let page = json(&reply);
        for row in page["data_streams"].as_array().unwrap() {
            rows.push(row["data_stream"].as_str().unwrap().to_owned());
        }
        let Some(next) = page["next_token"].as_str() else {
            break;
        };
        path = format!("{root}&next_token={next}");
    }
    assert_eq!(rows, ["logs-a", "logs-a", "logs-b"]);
}

#[test]
fn stream_ops_shard_cursor_counts_backing_once() {
    use oss_format::{FileLocation, ManifestEntry, ShardRef, encode_manifest};
    let r = rig();
    seeded(&r, "logs-a", 1);
    let name = ".ds-logs-a-000001";
    let mut buf = vec![0; BUF];
    let at = r.descriptors().resolve(name, &mut buf).unwrap();
    let Target::Index(mut record) = at.target else {
        panic!("index");
    };
    record.number_of_shards = 2;
    r.descriptors()
        .update(
            oss_meta::HeldAt::unsealed(at.generation),
            &record,
            &mut vec![0; BUF],
        )
        .unwrap()
        .unwrap();
    for shard in 0..2 {
        let entries = [ManifestEntry {
            name: "_0.si",
            location: FileLocation::Whole { term_dir: "t=1" }.encode(),
            length: 7,
        }];
        let key = ShardRef {
            index: name,
            uuid: "uuid-1",
            shard,
        }
        .manifest_key("")
        .unwrap();
        r.store
            .create_register(&key, &encode_manifest(1, None, &entries, -1, -1).unwrap())
            .unwrap();
    }
    let url = "/_data_stream/logs-a/_stats?size=1";
    let a = json(&call(&r, "GET", url, None));
    let b = json(&call(
        &r,
        "GET",
        &format!("{url}&next_token={}", a["next_token"].as_str().unwrap()),
        None,
    ));
    assert_eq!(a["backing_indices"], 1);
    assert_eq!(b["backing_indices"], 0);
    assert_eq!(b["data_streams"][0]["start_shard"], 1);
    assert!(b["next_token"].is_null());
    for page in [a, b] {
        assert_eq!(page["total_store_size_bytes"], 7);
    }
}
