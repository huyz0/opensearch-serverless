//! docs/specs/replication AC-10 to AC-12 through booted nodes' routes: a
//! follower started from a leader in another deployment's store, copied
//! once, write-blocked while it follows, and handed to writers by `_stop`.

#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]

use std::time::{Duration, Instant};

use crate::support;

use oss_node::boot::{Node, NodeConfig, start};
use oss_testkit::TempDir;

fn boot(root: &std::path::Path, extra: &[(&str, &str)]) -> Node {
    let root = root.display().to_string();
    let config = NodeConfig::from_lookup(|key| {
        if let Some((_, v)) = extra.iter().find(|(k, _)| *k == key) {
            return Some((*v).to_owned());
        }
        Some(
            match key {
                "OSS_NODE_ID" => "n1",
                "OSS_STORE" => "fs",
                "OSS_FS_ROOT" => root.as_str(),
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("valid");
    start(&config).expect("starts")
}

pub(crate) fn call(node: &Node, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(node.addr(), method, target, body.map(str::as_bytes))
}

fn json(reply: &support::Reply) -> serde_json::Value {
    serde_json::from_str(&reply.text()).expect("json")
}

const MAPPING: &str =
    r#"{"settings":{"number_of_shards":2},"mappings":{"properties":{"n":{"type":"integer"}}}}"#;

/// A leader deployment at `root` with `logs`, 20 documents over two
/// shards, published.
pub(crate) fn leader(root: &std::path::Path) {
    let node = boot(root, &[]);
    let r = call(&node, "PUT", "/logs", Some(MAPPING));
    assert_eq!(r.status, 200, "{}", r.text());
    let mut bulk = String::new();
    for n in 0..20 {
        bulk.push_str(&format!(
            "{{\"index\":{{\"_index\":\"logs\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n}}}\n"
        ));
    }
    let r = call(&node, "POST", "/_bulk?refresh=true", Some(&bulk));
    assert_eq!(r.status, 200, "{}", r.text());
    assert_eq!(json(&r)["errors"], false, "{}", r.text());
    let r = call(&node, "POST", "/logs/_flush", None);
    assert_eq!(r.status, 200, "{}", r.text());
}

/// A follower deployment at `root` that may read remote `east` at `leader`.
fn follower(root: &std::path::Path, leader: &std::path::Path, extra: &[(&str, &str)]) -> Node {
    let roots = leader.display().to_string();
    let mut all = vec![
        ("OSS_REPLICATION_REMOTE_ROOTS", roots.as_str()),
        ("OSS_JANITOR_EVERY_MS", "100"),
    ];
    all.extend_from_slice(extra);
    let node = boot(root, &all);
    let body = format!(
        r#"{{"persistent":{{"cluster.remote.east.store.type":"fs","cluster.remote.east.store.root":"{roots}"}}}}"#
    );
    let r = call(&node, "PUT", "/_cluster/settings", Some(&body));
    assert_eq!(r.status, 200, "{}", r.text());
    node
}

fn start_follow(node: &Node, follower: &str, alias: &str, index: &str) -> support::Reply {
    let body = format!(r#"{{"leader_alias":"{alias}","leader_index":"{index}"}}"#);
    call(
        node,
        "PUT",
        &format!("/_plugins/_replication/{follower}/_start"),
        Some(&body),
    )
}

fn status(node: &Node, follower: &str) -> serde_json::Value {
    let r = call(
        node,
        "GET",
        &format!("/_plugins/_replication/{follower}/_status"),
        None,
    );
    assert_eq!(r.status, 200, "{}", r.text());
    json(&r)
}

/// `follower`'s status once it is `want`, within 60 s.
pub(crate) fn wait_status(node: &Node, follower: &str, want: &str) -> serde_json::Value {
    let started = Instant::now();
    loop {
        let now = status(node, follower);
        if now["status"] == want {
            return now;
        }
        assert_ne!(now["status"], "FAILED", "{now}");
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "still {now}, waiting for {want}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The uuid of `index` on `node`.
fn uuid_of(node: &Node, index: &str) -> String {
    let r = call(
        node,
        "GET",
        &format!("/{index}/_settings?flat_settings=true"),
        None,
    );
    json(&r)[index]["settings"]["index.uuid"]
        .as_str()
        .expect("uuid")
        .to_owned()
}

/// Five more documents in the leader's `logs`, published, then one more
/// follow step of each shard landed into the follower at `root`, as the
/// stream worker will: the follower manifests move to term 2.
fn second_step(
    leader_root: &std::path::Path,
    follower_root: &std::path::Path,
    follower_uuid: &str,
) {
    use std::sync::Arc;

    use oss_blob::{BlobStore, FsStore};
    use oss_meta::{CopyBuffers, FollowCopy, Followed};
    let leader_uuid = {
        let node = boot(leader_root, &[]);
        let mut bulk = String::new();
        for n in 20..25 {
            bulk.push_str(&format!(
                "{{\"index\":{{\"_index\":\"logs\",\"_id\":\"d{n}\"}}}}\n{{\"n\":{n}}}\n"
            ));
        }
        let r = call(&node, "POST", "/_bulk?refresh=true", Some(&bulk));
        assert_eq!(json(&r)["errors"], false, "{}", r.text());
        let r = call(&node, "POST", "/logs/_flush", None);
        assert_eq!(r.status, 200, "{}", r.text());
        uuid_of(&node, "logs")
    };
    let leader: Arc<dyn BlobStore> = Arc::new(FsStore::new(leader_root).expect("store"));
    let follower: Arc<dyn BlobStore> = Arc::new(FsStore::new(follower_root).expect("store"));
    let copy = FollowCopy::new(leader, "", follower, "");
    let (mut read, mut write) = (vec![0u8; 1 << 16], vec![0u8; 1 << 16]);
    for shard in 0..2 {
        let step = copy
            .follow_shard(
                ("logs", &leader_uuid, shard),
                ("copy", follower_uuid, shard),
                &mut vec![0u8; 4 << 20],
                &mut CopyBuffers {
                    read: &mut read,
                    write: &mut write,
                },
                &|| false,
                &|| true,
            )
            .expect("steps");
        assert!(
            matches!(step, Followed::Landed { term: 2, .. }),
            "shard {shard}: {step:?}"
        );
    }
}

/// The head of `shard` of `index` in the store at `root`.
fn head_of(root: &std::path::Path, index: &str, shard: u32) -> oss_format::ShardHead {
    use std::sync::Arc;

    use oss_blob::{BlobState, FsStore, StateStore};
    let state = BlobState::new(Arc::new(FsStore::new(root).expect("store")));
    let mut buf = vec![0u8; 1 << 16];
    let read = state
        .read(
            &oss_cluster::heads::shard_head_key("", index, shard),
            &mut buf,
        )
        .expect("reads")
        .expect("a head");
    oss_format::ShardHead::parse(&buf[..read.len]).expect("parses")
}

/// The first write into `copy` that its write block does not refuse,
/// within 30 s.
fn write_once_unblocked(node: &Node) -> support::Reply {
    let started = Instant::now();
    loop {
        let r = call(
            node,
            "PUT",
            "/copy/_doc/x?refresh=true",
            Some(r#"{"n":99}"#),
        );
        if r.status != 403 || started.elapsed() > Duration::from_secs(30) {
            return r;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// `index`'s document count once it is `want`, within 30 s.
fn wait_count(node: &Node, index: &str, want: u64) {
    let started = Instant::now();
    loop {
        let r = call(node, "GET", &format!("/{index}/_count"), None);
        if r.status == 200 && json(&r)["count"] == want {
            return;
        }
        assert!(
            started.elapsed() < Duration::from_secs(30),
            "{index} count is {} {}, waiting for {want}",
            r.status,
            r.text()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_follower_is_copied_held_blocked_and_handed_to_writers_by_stop() {
    let leader_root = TempDir::new("follow-leader");
    let follower_root = TempDir::new("follow-follower");
    leader(leader_root.path());
    let node = follower(follower_root.path(), leader_root.path(), &[]);
    let r = start_follow(&node, "copy", "east", "logs");
    assert_eq!(r.status, 200, "{}", r.text());
    let synced = wait_status(&node, "copy", "SYNCING");
    // AC-13: the two shards its first steps landed on are swept here.
    assert_eq!(node.followed_shards(), 2);
    assert_eq!(synced["leader_alias"], "east");
    assert_eq!(synced["leader_index"], "logs");
    assert_eq!(synced["follower_index"], "copy");
    let r = call(&node, "GET", "/copy/_settings?flat_settings=true", None);
    assert_eq!(
        json(&r)["copy"]["settings"]["index.number_of_shards"],
        "2",
        "{}",
        r.text()
    );
    wait_count(&node, "copy", 20);
    // A follow step past the first: the writer after the stop must take
    // the shard above term 2.
    second_step(
        leader_root.path(),
        follower_root.path(),
        &uuid_of(&node, "copy"),
    );
    // Readers are told of a step by the stream worker, not yet here: the
    // count after the writer publishes holds the 25.

    // AC-11: held while it follows.
    let r = call(&node, "PUT", "/copy/_doc/x", Some(r#"{"n":99}"#));
    assert_eq!(r.status, 403, "{}", r.text());
    assert!(r.text().contains("cluster_block_exception"), "{}", r.text());
    let r = call(
        &node,
        "PUT",
        "/copy/_settings",
        Some(r#"{"index.blocks.write":false}"#),
    );
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("stop the replication"), "{}", r.text());

    // AC-12: stopped, the follower is a plain index.
    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/copy/_stop",
        Some("{}"),
    );
    assert_eq!(r.status, 200, "{}", r.text());
    // Writers sweep them from the stop on.
    assert_eq!(node.followed_shards(), 0);
    // As the stock plugin, which forgets a stopped follow.
    assert_eq!(
        status(&node, "copy")["status"],
        "REPLICATION NOT IN PROGRESS"
    );
    // Each head stands unowned one past the second step's term, so the
    // first writer takes the shard above any step that copied into it.
    for shard in 0..2 {
        let head = head_of(follower_root.path(), "copy", shard);
        assert_eq!((head.term, head.owner_node_id), (3, None), "shard {shard}");
    }
    // The node's routing cache sees the lifted block within its refresh.
    let r = write_once_unblocked(&node);
    assert_eq!(r.status, 201, "{}", r.text());
    let r = call(&node, "GET", "/copy/_doc/d22", None);
    assert_eq!(r.status, 200, "the second step's documents: {}", r.text());
    // Several janitor sweeps run at 100 ms.
    std::thread::sleep(Duration::from_millis(600));
    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/copy/_stop",
        Some("{}"),
    );
    assert_eq!(
        r.status,
        200,
        "a second stop finishes nothing more: {}",
        r.text()
    );
    drop(node);
    let node = boot(follower_root.path(), &[]);
    // A realtime get opens the writer's shard after a restart, which a
    // search alone does not yet (as for any index).
    let r = call(&node, "GET", "/copy/_doc/x", None);
    assert_eq!(r.status, 200, "{}", r.text());
    wait_count(&node, "copy", 26);
}

#[test]
fn a_start_is_refused_for_a_name_held_an_unknown_remote_or_leader_and_a_bucketed_leader() {
    let leader_root = TempDir::new("follow-refusals-leader");
    let follower_root = TempDir::new("follow-refusals-follower");
    leader(leader_root.path());
    {
        // A one-shard index joins a shared bucket where buckets are on.
        let node = boot(leader_root.path(), &[("OSS_BUCKETS_ENABLED", "true")]);
        let r = call(&node, "PUT", "/one", None);
        assert_eq!(r.status, 200, "{}", r.text());
    }
    let node = follower(follower_root.path(), leader_root.path(), &[]);
    let r = call(&node, "PUT", "/taken", None);
    assert_eq!(r.status, 200, "{}", r.text());
    let r = start_follow(&node, "taken", "east", "logs");
    assert_eq!(r.status, 400, "{}", r.text());
    assert!(r.text().contains("resource_already_exists"), "{}", r.text());
    let r = start_follow(&node, "copy", "west", "logs");
    assert_eq!(r.status, 404, "{}", r.text());
    let r = start_follow(&node, "copy", "east", "nothing");
    assert_eq!(r.status, 404, "{}", r.text());
    assert!(r.text().contains("index_not_found"), "{}", r.text());
    let r = start_follow(&node, "copy", "east", "one");
    assert_eq!(r.status, 501, "{}", r.text());
    // Nothing was made by a refused start.
    let r = call(&node, "GET", "/copy", None);
    assert_eq!(r.status, 404, "{}", r.text());
    let r = call(&node, "GET", "/_plugins/_replication/copy/_status", None);
    assert_eq!(json(&r)["status"], "REPLICATION NOT IN PROGRESS");
    let r = call(
        &node,
        "POST",
        "/_plugins/_replication/copy/_stop",
        Some("{}"),
    );
    assert_eq!(r.status, 404, "{}", r.text());
}

#[test]
fn the_routes_are_refused_with_replication_off() {
    let leader_root = TempDir::new("follow-off-leader");
    let follower_root = TempDir::new("follow-off-follower");
    leader(leader_root.path());
    let node = follower(
        follower_root.path(),
        leader_root.path(),
        &[("OSS_REPLICATION", "false")],
    );
    let r = start_follow(&node, "copy", "east", "logs");
    assert_eq!(r.status, 403, "{}", r.text());
    assert!(
        r.text().contains("serverless.replication.enabled"),
        "{}",
        r.text()
    );
    let r = call(&node, "GET", "/copy", None);
    assert_eq!(r.status, 404, "{}", r.text());
}
