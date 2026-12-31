//! docs/specs/serverless-clusters, slot moves: a source seals the shards of
//! an index in a frozen slot; the seal outlives the map and the process,
//! and lifting it lets writes in again.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use oss_testkit::TempDir;

use crate::serverless_clusters_forward::{boot, map, send};

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("{e}: {text}"))
}

/// The PUTs a node has made, from its metrics.
fn puts(node: &oss_node::boot::Node) -> f64 {
    let reply = crate::support::request(node.addr(), "GET", "/_prometheus/metrics", None);
    reply
        .text()
        .lines()
        .filter(|l| l.starts_with("oss_s3_requests_total{op=\"put\"}"))
        .filter_map(|l| l.rsplit(' ').next()?.trim().parse::<f64>().ok())
        .sum()
}

fn refused_sealed(node: &oss_node::boot::Node, id: u32) {
    let (status, text) = send(node, "PUT", &format!("/tenant-42_x/_doc/{id}"), Some("{}"));
    assert_eq!(status, 503, "{text}");
    assert_eq!(
        json(&text)["error"]["type"],
        "serverless_slot_sealed",
        "{text}"
    );
}

// AC-28
#[test]
fn a_sealed_shard_takes_no_write_until_lifted_even_after_a_restart() {
    let dir = TempDir::new("moves-seal");
    let a = boot(dir.path(), "na");
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    map(&a, "a", &origins, "1;_;0-16383=a");
    let (status, text) = send(
        &a,
        "PUT",
        "/tenant-42_x",
        Some(r#"{"settings":{"number_of_shards":2}}"#),
    );
    assert_eq!(status, 200, "{text}");
    for id in 0..20 {
        let (status, text) = send(&a, "PUT", &format!("/tenant-42_x/_doc/{id}"), Some("{}"));
        assert_eq!(status, 201, "{text}");
    }
    let (status, text) = send(&a, "PUT", "/tenant-42_x/_alias/tenant-42_all", None);
    assert_eq!(status, 200, "{text}");
    let seal = "/_serverless/slot_moves/_seal?index=tenant-42_x";
    // Not frozen yet, no index, a bad flag, the cluster's own: refused.
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 409, "{text}");
    map(&a, "a", &origins, "2;_;0-5000=a>b;5001-16383=a");
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 409, "{text}");
    map(&a, "a", &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let (status, text) = send(&a, "POST", "/_serverless/slot_moves/_seal", None);
    assert_eq!(status, 400, "{text}");
    let (status, text) = send(
        &a,
        "POST",
        "/_serverless/slot_moves/_seal?index=nope_x",
        None,
    );
    assert_eq!(status, 404, "{text}");
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=maybe"), None);
    assert_eq!(status, 400, "{text}");
    for bad in ["&move=a/b", "&move=", "&lift=true&move=m"] {
        let (status, text) = send(&a, "POST", &format!("{seal}{bad}"), None);
        assert_eq!(status, 400, "{bad}: {text}");
    }
    let (status, text) = send(
        &a,
        "POST",
        "/_serverless/slot_moves/_seal?index=.plugins-ml-config",
        None,
    );
    assert_eq!(status, 409, "{text}");
    let (status, text) = send(
        &a,
        "POST",
        "/_serverless/slot_moves/_seal?index=tenant-42_all",
        None,
    );
    assert_eq!(status, 400, "{text}");
    // Sealed: both shards, the seal naming its move, then sealed again
    // naming none, which clears the move.
    let (status, text) = send(&a, "POST", &format!("{seal}&move=0-5000-b-3-17"), None);
    assert_eq!(status, 200, "{text}");
    let answer = json(&text);
    assert_eq!(answer["shards"], 2, "{text}");
    assert_eq!(answer["failed"], 0, "{text}");
    assert_eq!(sealed_by(&a), Some("0-5000-b-3-17".to_owned()));
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 200, "{text}");
    assert_eq!(sealed_by(&a), None);
    // Asked again, it writes nothing; a node's own writes elsewhere may
    // fall in a window, so the count is taken until one holds only it.
    let quiet = (0..20).any(|_| {
        let before = puts(&a);
        let (status, text) = send(&a, "POST", seal, None);
        assert_eq!(status, 200, "{text}");
        puts(&a) == before
    });
    assert!(quiet, "a second seal wrote to the store");
    // Thawed in the map, the seal still refuses writes.
    map(&a, "a", &origins, "4;_;0-5000=a>b;5001-16383=a");
    refused_sealed(&a, 100);
    // Every write acknowledged before the seal reads back after a restart,
    // and the process that takes the shards keeps the seal.
    drop(a);
    let a = boot(dir.path(), "na");
    for id in 101..111 {
        refused_sealed(&a, id);
    }
    // A reader may answer behind until the writer opened the shards again.
    let counted = (0..50).find_map(|_| {
        let (status, text) = send(&a, "GET", "/tenant-42_x/_count", None);
        if status == 200 && json(&text)["_shards"]["failed"] == 0 {
            return Some(json(&text)["count"].clone());
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        None
    });
    assert_eq!(counted, Some(serde_json::json!(20)));
    // Lifted while the move has not ended: writes go on.
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=true"), None);
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(&a, "PUT", "/tenant-42_x/_doc/102", Some("{}"));
    assert_eq!(status, 201, "{text}");
}

/// The move `tenant-42_x`'s seal names, as its settings show it.
fn sealed_by(a: &oss_node::boot::Node) -> Option<String> {
    let (status, text) = send(a, "GET", "/tenant-42_x/_settings?flat_settings=true", None);
    assert_eq!(status, 200, "{text}");
    json(&text)["tenant-42_x"]["settings"]["index.serverless.sealed_by_move"]
        .as_str()
        .map(str::to_owned)
}

/// A node on `root` whose lease view refreshes fast, so two nodes see each
/// other as writers within a second.
fn boot_member(root: &std::path::Path, id: &str) -> oss_node::boot::Node {
    let root = root.display().to_string();
    let config = oss_node::boot::NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => id,
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_LEASE_TTL_MS" => "3000",
                "OSS_LEASE_REFRESH_MS" => "200",
                "OSS_CLUSTER_SETTINGS_POLL_MS" => "50",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    oss_node::boot::start(&config).expect("starts")
}

fn nodes_seen(node: &oss_node::boot::Node) -> u64 {
    let (status, text) = send(node, "GET", "/_cluster/health", None);
    assert_eq!(status, 200, "{text}");
    json(&text)["number_of_nodes"].as_u64().unwrap_or(0)
}

// AC-29
#[test]
fn a_seal_asked_of_one_node_seals_the_shards_another_node_holds() {
    let dir = TempDir::new("moves-seal-remote");
    let a = boot_member(dir.path(), "na");
    let b = boot_member(dir.path(), "nb");
    let started = std::time::Instant::now();
    while nodes_seen(&a) < 2 || nodes_seen(&b) < 2 {
        assert!(started.elapsed().as_secs() < 20, "the nodes never met");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // Of four shards, rendezvous places some on each node.
    let on_b = (0..4)
        .filter(|&s| {
            oss_cluster::placement::owner(
                oss_cluster::placement::ShardKey::new("tenant-42_x", s),
                ["na", "nb"],
            ) == Some("nb")
        })
        .count();
    assert!(on_b > 0 && on_b < 4, "{on_b} of 4 shards on nb");
    // One root is one cluster: the map is written once, read by both.
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    map(&a, "a", &origins, "1;_;0-16383=a");
    let (status, text) = send(
        &a,
        "PUT",
        "/tenant-42_x",
        Some(r#"{"settings":{"number_of_shards":4}}"#),
    );
    assert_eq!(status, 200, "{text}");
    for id in 0..40 {
        let (status, text) = send(&a, "PUT", &format!("/tenant-42_x/_doc/{id}"), Some("{}"));
        assert_eq!(status, 201, "{text}");
    }
    map(&a, "a", &origins, "2;_;0-5000=a>b;5001-16383=a");
    map(&a, "a", &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let seal = "/_serverless/slot_moves/_seal?index=tenant-42_x";
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 200, "{text}");
    let answer = json(&text);
    assert_eq!(answer["shards"], 4, "{text}");
    assert_eq!(answer["failed"], 0, "{text}");
    // Thawed, written through b, every shard refuses: b's own and a's.
    map(&a, "a", &origins, "4;_;0-5000=a>b;5001-16383=a");
    let refused = (100..140)
        .filter(|id| {
            (0..100).any(|_| {
                let (status, text) =
                    send(&b, "PUT", &format!("/tenant-42_x/_doc/{id}"), Some("{}"));
                assert_eq!(status, 503, "{text}");
                let kind = json(&text)["error"]["type"].clone();
                if kind == "serverless_slot_frozen" {
                    // b has not read the thaw yet.
                    std::thread::sleep(std::time::Duration::from_millis(20));
                    return false;
                }
                kind == "serverless_slot_sealed"
            })
        })
        .count();
    assert_eq!(refused, 40, "writes through b passed the seal");
    // Lifted through a, b's shards take writes again.
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=true"), None);
    assert_eq!(status, 200, "{text}");
    for id in 100..140 {
        let (status, text) = send(&b, "PUT", &format!("/tenant-42_x/_doc/{id}"), Some("{}"));
        assert_eq!(status, 201, "{text}");
    }
}

/// A node with buckets on, on `root`.
fn boot_buckets(root: &std::path::Path) -> oss_node::boot::Node {
    let root = root.display().to_string();
    let config = oss_node::boot::NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "na",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => crate::spare_addr(),
                "OSS_BUCKETS_ENABLED" => "true",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    oss_node::boot::start(&config).expect("starts")
}

/// The bucket `index` is a member of, and its uuid.
fn member_of(root: &std::path::Path, index: &str) -> (String, String) {
    use oss_blob::BlobStore as _;
    let store = oss_blob::FsStore::new(root).expect("store");
    let mut buf = vec![0u8; 1 << 20];
    let key = oss_format::descriptor_key("", index).expect("key");
    let read = store
        .read_register(&key, &mut buf)
        .expect("reads")
        .expect("exists");
    let oss_format::DescriptorRecord::Index(record) =
        oss_format::DescriptorRecord::parse(&buf[..read.len]).expect("descriptor")
    else {
        panic!("an index");
    };
    (
        record.bucket.expect("bucketed").to_string(),
        record.uuid.to_string(),
    )
}

/// The bucket `index` is a member of, and the bucket manifest as stored.
fn bucket_of(root: &std::path::Path, index: &str) -> (String, Vec<u8>) {
    use oss_blob::BlobStore as _;
    let store = oss_blob::FsStore::new(root).expect("store");
    let (bucket, _) = member_of(root, index);
    let key = oss_format::bucket_manifest_key("", &bucket).expect("key");
    let mut value = vec![0u8; 1 << 20];
    let read = store
        .read_register(&key, &mut value)
        .expect("reads")
        .expect("exists");
    value.truncate(read.len);
    (bucket, value)
}

fn write(node: &oss_node::boot::Node, index: &str, id: u32) -> (u16, String) {
    send(node, "PUT", &format!("/{index}/_doc/{id}"), Some("{}"))
}

// AC-30
#[test]
fn a_sealed_bucket_member_takes_no_write_and_its_sibling_does() {
    let dir = TempDir::new("moves-seal-member");
    let a = boot_buckets(dir.path());
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    map(&a, "a", &origins, "1;_;0-16383=a");
    // tenant-42 (slot 3554) moves; initech (slot 11329) stays. One bucket.
    let one = r#"{"settings":{"number_of_shards":1,"index.serverless.bucket_group":"g"}}"#;
    for index in ["tenant-42_x", "initech_y"] {
        let (status, text) = send(&a, "PUT", &format!("/{index}"), Some(one));
        assert_eq!(status, 200, "{text}");
        for id in 0..10 {
            let (status, text) = write(&a, index, id);
            assert_eq!(status, 201, "{text}");
        }
    }
    let (bucket, _) = bucket_of(dir.path(), "tenant-42_x");
    assert_eq!(bucket_of(dir.path(), "initech_y").0, bucket, "one bucket");
    map(&a, "a", &origins, "2;_;0-5000=a>b;5001-16383=a");
    map(&a, "a", &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let seal = "/_serverless/slot_moves/_seal?index=tenant-42_x";
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["failed"], 0, "{text}");
    let (_, manifest) = bucket_of(dir.path(), "tenant-42_x");
    let text = String::from_utf8(manifest).expect("a sealed bucket is JSON");
    assert_eq!(
        text.matches("\"serverless_sealed\":true").count(),
        1,
        "{text}"
    );
    // Thawed: the member refuses, its sibling in the same bucket writes.
    map(&a, "a", &origins, "4;_;0-5000=a>b;5001-16383=a");
    let (status, text) = write(&a, "tenant-42_x", 100);
    assert_eq!(status, 503, "{text}");
    assert_eq!(json(&text)["error"]["type"], "serverless_slot_sealed");
    let (status, text) = write(&a, "initech_y", 100);
    assert_eq!(status, 201, "{text}");
    // A new process takes the bucket and reads the seal from the manifest.
    drop(a);
    let a = boot_buckets(dir.path());
    let (status, text) = write(&a, "tenant-42_x", 101);
    assert_eq!(status, 503, "{text}");
    assert_eq!(json(&text)["error"]["type"], "serverless_slot_sealed");
    let (status, text) = write(&a, "initech_y", 101);
    assert_eq!(status, 201, "{text}");
    // Lifted: the member writes again, and the bucket is compact again.
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=true"), None);
    assert_eq!(status, 200, "{text}");
    let (status, text) = write(&a, "tenant-42_x", 102);
    assert_eq!(status, 201, "{text}");
    let (status, text) = send(&a, "POST", "/tenant-42_x/_refresh", None);
    assert_eq!(status, 200, "{text}");
    let (_, manifest) = bucket_of(dir.path(), "tenant-42_x");
    assert!(!String::from_utf8_lossy(&manifest).contains("serverless_sealed"));
    assert!(manifest.starts_with(b"OSBM"), "compact again once unsealed");
}

// AC-30
#[test]
fn a_seal_landing_after_the_holder_opened_refuses_its_next_writes() {
    let dir = TempDir::new("moves-seal-member-late");
    let a = boot_buckets(dir.path());
    let origins = format!("a=http://{},b=http://127.0.0.1:1", a.addr());
    map(&a, "a", &origins, "1;_;0-16383=a");
    let one = r#"{"settings":{"number_of_shards":1,"index.serverless.bucket_group":"g"}}"#;
    let (status, text) = send(&a, "PUT", "/tenant-42_x", Some(one));
    assert_eq!(status, 200, "{text}");
    let (status, text) = write(&a, "tenant-42_x", 1);
    assert_eq!(status, 201, "{text}");
    let (status, text) = send(&a, "POST", "/tenant-42_x/_refresh", None);
    assert_eq!(status, 200, "{text}");
    // Another process seals the entry: this process opened the member
    // unsealed, as a take racing a seal leaves it.
    let (bucket, uuid) = member_of(dir.path(), "tenant-42_x");
    let store = std::sync::Arc::new(oss_blob::FsStore::new(dir.path()).expect("store"));
    let other = oss_writer::bucket::BucketCommits::new(oss_writer::bucket::BucketStore::new(
        store,
        "",
        oss_writer::bucket::ManifestWrite::Json,
    ));
    other.seal(&bucket, &uuid, true).expect("seals");
    let (status, text) = write(&a, "tenant-42_x", 2);
    assert_eq!(status, 201, "{text}");
    // The seal's own publish meets the entry's seal: the shard takes no
    // write from then on, and the seal is refused.
    let seal = "/_serverless/slot_moves/_seal?index=tenant-42_x";
    map(&a, "a", &origins, "2;_;0-5000=a>b;5001-16383=a");
    map(&a, "a", &origins, "3;_;0-5000=a>b!;5001-16383=a");
    let (status, text) = send(&a, "POST", seal, None);
    assert!(status != 200 || json(&text)["failed"] == 1, "{text}");
    map(&a, "a", &origins, "4;_;0-5000=a>b;5001-16383=a");
    let (status, text) = write(&a, "tenant-42_x", 3);
    assert_eq!(status, 503, "{text}");
    assert_eq!(json(&text)["error"]["type"], "serverless_slot_sealed");
    // Asked again, the seal does not call the acknowledged write sealed.
    map(&a, "a", &origins, "5;_;0-5000=a>b!;5001-16383=a");
    let (status, text) = send(&a, "POST", seal, None);
    assert!(
        text.contains("took writes the seal keeps from landing"),
        "{status} {text}"
    );
    // A new process cannot open the member: its log holds a write the
    // entry's seal keeps out. A lift clears the entry, opens the member and
    // a seal then lands the acknowledged write.
    drop(a);
    let a = boot_buckets(dir.path());
    map(&a, "a", &origins, "6;_;0-5000=a>b;5001-16383=a");
    let (status, text) = write(&a, "tenant-42_x", 4);
    assert_ne!(status, 201, "{text}");
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=true"), None);
    assert_eq!(status, 200, "{text}");
    let (_, manifest) = bucket_of(dir.path(), "tenant-42_x");
    assert!(!String::from_utf8_lossy(&manifest).contains("serverless_sealed"));
    map(&a, "a", &origins, "7;_;0-5000=a>b!;5001-16383=a");
    let (status, text) = send(&a, "POST", seal, None);
    assert_eq!(status, 200, "{text}");
    assert_eq!(json(&text)["failed"], 0, "{text}");
    let (_, manifest) = bucket_of(dir.path(), "tenant-42_x");
    let text = String::from_utf8(manifest).expect("a sealed bucket is JSON");
    assert!(text.contains("\"version\":2"), "{text}");
    map(&a, "a", &origins, "8;_;0-5000=a>b;5001-16383=a");
    let (status, text) = send(&a, "POST", &format!("{seal}&lift=true"), None);
    assert_eq!(status, 200, "{text}");
    let (status, text) = send(&a, "GET", "/tenant-42_x/_doc/2", None);
    assert_eq!(
        status, 200,
        "the write acknowledged before the seal: {text}"
    );
}
