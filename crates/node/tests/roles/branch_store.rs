//! Branches boot independently and serve ordinary document APIs.
#![cfg(all(feature = "reader", feature = "writer", feature = "coordinator"))]
use crate::support;
use oss_node::boot::{self, Node, NodeConfig};
use oss_testkit::TempDir;

fn env(root: &str, key: &str) -> Option<String> {
    Some(
        match key {
            "OSS_STORE" => "fs",
            "OSS_FS_ROOT" => root,
            "OSS_NODE_ID" => "base-writer",
            "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
            // This test forks and restarts children on a shared filesystem.
            // Give renewal room for slow CI disks during that work.
            "OSS_LEASE_TTL_MS" => "60000",
            _ => return None,
        }
        .to_owned(),
    )
}

fn node(root: &str, branch: Option<&str>) -> Node {
    let config = NodeConfig::from_lookup(|key| match key {
        "OSS_BASE" if branch.is_none() => Some("sealed/".to_owned()),
        "OSS_BRANCH" => branch.map(str::to_owned),
        "OSS_NODE_ID" => Some(branch.unwrap_or("source").to_owned()),
        _ => env(root, key),
    })
    .unwrap();
    boot::start(&config).unwrap()
}

fn write(node: &Node, index: &str, id: &str) {
    let r = support::request(
        node.addr(),
        "PUT",
        &format!("/{index}/_doc/{id}?refresh=true"),
        Some(br#"{"value":42}"#),
    );
    assert!(matches!(r.status, 200 | 201), "{index}/{id} {}", r.text());
}

#[track_caller]
fn drain(node: Node) {
    let pass = node.retire(60_000);
    assert!(pass.failed.is_empty(), "{:?}", pass.failed);
    assert_eq!((pass.unfinished, pass.busy), (0, 0));
}

#[track_caller]
fn count(node: &Node, index: &str) -> usize {
    let r = support::request(node.addr(), "GET", &format!("/{index}/_search"), None);
    assert_eq!(r.status, 200, "{}", r.text());
    let json: serde_json::Value = serde_json::from_str(&r.text()).unwrap();
    json["hits"]["hits"].as_array().unwrap().len()
}

fn take_head_before_first_publication(dir: &TempDir, source: &Node) {
    use oss_blob::{BlobStore, FsStore};
    use oss_format::{DescriptorRecord, ShardHead};
    let index = "pending";
    let created = support::request(source.addr(), "PUT", "/pending", Some(br#"{}"#));
    assert_eq!(created.status, 200, "{}", created.text());
    let store = oss_blob::branch::live::LiveStore::open(
        std::sync::Arc::new(FsStore::new(dir.path()).unwrap()),
        "main/",
    )
    .unwrap();
    let mut buf = vec![0; 1 << 20];
    let r = store
        .read_register("main/indices/pending", &mut buf)
        .unwrap()
        .unwrap();
    let DescriptorRecord::Index(d) = DescriptorRecord::parse(&buf[..r.len]).unwrap() else {
        panic!()
    };
    let head = ShardHead {
        index: index.into(),
        shard: 0,
        term: 37,
        owner_node_id: Some("owner".into()),
        owner_ephemeral_id: None,
        lease_expires_at_millis: 9999999999999,
        index_uuid: Some(d.uuid.to_string()),
        writers: vec!["owner".into()],
        sealed: false,
    };
    let key = oss_cluster::heads::shard_head_key("main/", index, 0);
    assert!(matches!(
        store
            .create_register(&key, &head.to_bytes().unwrap())
            .unwrap(),
        oss_blob::SwapOutcome::Applied(_)
    ));
}

#[test]
fn branch_live_source_keeps_serving_both_scopes() {
    exercise_live("init-live main/")
}

#[test]
fn branch_live_wide_serves_both_scopes() {
    exercise_live("init-live main/ --wide")
}

#[test]
fn branch_live_logical_serves_both_scopes() {
    exercise_live("init-live main/ --logical")
}

#[test]
fn branch_live_separate_writer_journals_serve_both_scopes() {
    exercise_live("init-live main/ --writers source,peer")
}

#[test]
fn branch_global_serves_both_scopes() {
    exercise_mode("init-live main/ --logical", true)
}

fn exercise_live(init: &str) {
    exercise_mode(init, false)
}

fn exercise_mode(init: &str, global: bool) {
    let dir = TempDir::new("live-source");
    let root = dir.path().display().to_string();
    let settings = |key: &str| match key {
        // Test the published cut. A refreshed overlay may still be WAL-only.
        "OSS_COMMIT_STAGING" | "OSS_TAIL_OVERLAY" => Some("false".to_owned()),
        "OSS_BRANCH_CATALOG" => Some("main/".to_string()),
        _ => env(&root, key),
    };
    let command =
        |args: &str| boot::branch::command(args.split_whitespace().map(str::to_owned), settings);
    let start = |name: Option<&str>| {
        let config = NodeConfig::from_lookup(|key| match key {
            "OSS_BASE" if name.is_none() => Some("main/".to_owned()),
            "OSS_BRANCH" => name.map(str::to_owned),
            "OSS_NODE_ID" => Some(name.unwrap_or("source").to_owned()),
            _ => settings(key),
        })
        .unwrap();
        boot::start(&config).unwrap()
    };
    command(init).unwrap();
    let source = start(None);
    for index in ["logs", "orders"] {
        write(&source, index, "before");
    }
    take_head_before_first_publication(&dir, &source);
    let via = if global {
        " --via source --global --recoverable"
    } else if init.ends_with("--wide") || init.ends_with("--logical") {
        " --via source"
    } else {
        ""
    };
    command(&format!("create all --live-base main/{via}")).unwrap();
    command(&format!("create one --live-base main/ --index logs{via}")).unwrap();
    assert!(command("create wrong --live-base main/ --index absent").is_err());
    if global {
        command("status").unwrap();
        command("status --after all").unwrap();
        command("create one --live-base main/ --index logs --via gone --global --recoverable")
            .unwrap();
        command(&format!("create all --live-base main/{via}")).unwrap();
    }
    write(&source, "logs", "after");
    assert_eq!(count(&source, "logs"), 2);
    let all = start(Some("all"));
    assert_eq!(count(&all, "pending"), 0);
    write(&all, "pending", "first");
    assert_eq!(count(&all, "pending"), 1);
    assert_eq!(count(&all, "logs"), 1);
    assert_eq!(count(&all, "orders"), 1);
    write(&all, "logs", "cluster");
    assert_eq!(count(&all, "logs"), 2);
    let one = start(Some("one"));
    assert_eq!(count(&one, "logs"), 1);
    assert_eq!(
        support::request(one.addr(), "GET", "/orders/_search", None).status,
        404
    );
    write(&one, "logs", "index");
    assert_eq!(count(&one, "logs"), 2);
    drain(one);
    drain(all);
    command("drop all").unwrap();
    command("purge all").unwrap();
    command("gc").unwrap();
    let again = start(Some("one"));
    assert_eq!(count(&again, "logs"), 2);
    assert_eq!(
        support::request(again.addr(), "GET", "/logs/_doc/after", None).status,
        404
    );
    write(&source, "logs", "later");
    assert_eq!(count(&source, "logs"), 3);
    drain(again);
    drain(source);
}

#[test]
fn branch_cluster_and_single_index_support_independent_writes() {
    let dir = TempDir::new("branch-live");
    let root = dir.path().display().to_string();
    {
        let source = node(&root, None);
        write(&source, "logs", "a");
        write(&source, "products", "b");
        assert_eq!(count(&source, "logs"), 1);
        drain(source);
    }
    let command = |args: &str| {
        boot::branch::command(args.split_whitespace().map(str::to_owned), |key| {
            env(&root, key)
        })
    };
    assert!(command("create staging --sealed-base sealed/").is_err());
    command("seal sealed/ --drained").unwrap();
    assert!(
        boot::persisted::node_config(|key| if key == "OSS_BASE" {
            Some("sealed/".into())
        } else {
            env(&root, key)
        })
        .is_err()
    );
    command("create staging --sealed-base sealed/").unwrap();
    command("create dev --sealed-base sealed/ --index logs").unwrap();
    assert!(command("create broken --sealed-base sealed/ --index missing").is_err());
    {
        let staging = node(&root, Some("staging"));
        assert_eq!(count(&staging, "logs"), 1);
        assert_eq!(count(&staging, "products"), 1);
        let deleted = support::request(staging.addr(), "DELETE", "/products", None);
        assert_eq!(deleted.status, 200, "{}", deleted.text());
        write(&staging, "logs", "c");
        assert_eq!(count(&staging, "logs"), 2);
        drain(staging);
    }
    {
        let dev = node(&root, Some("dev"));
        assert_eq!(count(&dev, "logs"), 1);
        assert_eq!(
            support::request(dev.addr(), "GET", "/products/_search", None).status,
            404
        );
        write(&dev, "logs", "d");
        assert_eq!(count(&dev, "logs"), 2);
        drain(dev);
    }
    let staging = node(&root, Some("staging"));
    assert_eq!(count(&staging, "logs"), 2);
    assert_eq!(
        support::request(staging.addr(), "GET", "/products/_search", None).status,
        404
    );
    assert_eq!(
        support::request(staging.addr(), "GET", "/logs/_doc/d", None).status,
        404
    );
    assert!(command("purge dev").is_err());
    command("drop dev").unwrap();
    command("purge dev").unwrap();
    command("create sibling --sealed-base sealed/").unwrap();
    let sibling = node(&root, Some("sibling"));
    assert_eq!(count(&sibling, "products"), 1);
    assert_eq!(count(&sibling, "logs"), 1);
    drain(sibling);
    drain(staging);
    assert!(
        boot::persisted::node_config(|key| if key == "OSS_BRANCH" {
            Some("dev".into())
        } else {
            env(&root, key)
        })
        .is_err()
    );
}

#[test]
#[ignore = "loopback latency probe, run serially on an idle machine"]
fn branch_loopback_latency() {
    use oss_blob::{Emulator, emulator::http::S3Server, s3::sigv4::Credentials};
    use std::{sync::Arc, time::Instant};
    for (live, retained) in [(false, false), (true, false), (true, true)] {
        let emulator = Arc::new(Emulator::new(1 << 30, 7));
        let server = S3Server::start(
            emulator.clone(),
            "branch-probe",
            "us-east-1",
            Credentials::new("test", "test"),
        )
        .unwrap();
        let endpoint = server.endpoint();
        let settings = |key: &str| {
            Some(
                match key {
                    "OSS_STORE" => "s3",
                    "OSS_S3_ENDPOINT" => &endpoint,
                    "OSS_S3_BUCKET" => "branch-probe",
                    "OSS_S3_REGION" => "us-east-1",
                    "OSS_S3_ACCESS_KEY" | "OSS_S3_SECRET_KEY" => "test",
                    "OSS_NODE_ID" => "source",
                    "OSS_BASE" => "main/",
                    "OSS_BRANCH_CATALOG" if live => "main/",
                    "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                    "OSS_LEASE_TTL_MS" => "60000",
                    "OSS_COMMIT_STAGING" | "OSS_TAIL_OVERLAY" => "false",
                    _ => return None,
                }
                .to_owned(),
            )
        };
        let command = |args: &str| {
            boot::branch::command(args.split_whitespace().map(str::to_owned), settings)
        };
        if live {
            command(if retained {
                "init-live main/ --logical-retain-small"
            } else {
                "init-live main/ --logical"
            })
            .unwrap();
        }
        let source = boot::start(&NodeConfig::from_lookup(settings).unwrap()).unwrap();
        for _ in 0..8 {
            write(&source, "logs", "doc");
            assert_eq!(count(&source, "logs"), 1);
        }
        for phase in 0..=usize::from(live) {
            if phase == 1 {
                command("create test --live-base main/ --recoverable --via source --global")
                    .unwrap();
            }
            let mut write_calls = 0;
            let mut search_calls = 0;
            let mut writes = [0u128; 128];
            let mut searches = [0u128; 128];
            for (w, s) in writes.iter_mut().zip(searches.iter_mut()) {
                let before = server.requests();
                let now = Instant::now();
                write(&source, "logs", "doc");
                *w = now.elapsed().as_micros();
                let after_write = server.requests();
                write_calls += after_write - before;
                let now = Instant::now();
                assert_eq!(count(&source, "logs"), 1);
                *s = now.elapsed().as_micros();
                search_calls += server.requests() - after_write;
            }
            let baseline = server.requests();
            for _ in 0..128 {
                assert_eq!(count(&source, "logs"), 1);
            }
            let steady = server.requests() - baseline;
            writes.sort_unstable();
            searches.sort_unstable();
            println!(
                "loopback live={live} retained={retained} pinned={phase} samples=128 write_calls={write_calls} search_calls={search_calls} steady_search_calls={steady} write_refresh_p99_us={} search_p99_us={}",
                writes[126], searches[126]
            );
        }
        drain(source);
    }
}

#[path = "branch_security.rs"]
mod security;
