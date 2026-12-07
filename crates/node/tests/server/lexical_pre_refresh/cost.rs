//! Meter the existing tail route separately from node background traffic.

use std::sync::Arc;
use std::time::{Duration, Instant};

use oss_blob::emulator::http::S3Server;
use oss_blob::s3::sigv4::Credentials;
use oss_blob::{BlobStore, Emulator, S3Op};
use oss_node::boot::{StoreChoice, start};
use oss_node::writer::RefreshVisibility;
use oss_testkit::TempDir;
use serde_json::json;

use super::{call, config, create, ids, search};
use crate::support;

#[derive(Debug, PartialEq, Eq)]
struct Traffic {
    operations: [u64; S3Op::ALL.len()],
    read: u64,
    written: u64,
}

fn traffic(server: &S3Server) -> Traffic {
    let meter = server.store().meter();
    Traffic {
        operations: S3Op::ALL.map(|op| meter.count(op)),
        read: meter.bytes_read(),
        written: meter.bytes_written(),
    }
}

fn delta(after: &Traffic, before: &Traffic) -> Traffic {
    Traffic {
        operations: std::array::from_fn(|i| {
            after.operations[i]
                .checked_sub(before.operations[i])
                .unwrap()
        }),
        read: after.read.checked_sub(before.read).unwrap(),
        written: after.written.checked_sub(before.written).unwrap(),
    }
}

fn puts(server: &S3Server, prefix: &str) -> usize {
    let seen = server.seen();
    // The HTTP log is bounded. Refuse a truncated observation, rather than
    // treating a dropped request as evidence that nothing was published.
    assert_eq!(u64::try_from(seen.len()).unwrap(), server.requests());
    seen.iter()
        .filter(|r| r.method == "PUT" && r.target.starts_with(prefix))
        .count()
}

// docs/specs/lexical-pre-refresh AC-5
#[test]
fn steady_pre_refresh_changes_do_not_publish_or_read_the_store() {
    support::no_lone_change_hook();
    let server = S3Server::start(
        Arc::new(Emulator::new(1 << 24, 23)),
        "lexical",
        "us-east-1",
        Credentials::new("access", "secret"),
    )
    .unwrap();
    let dir = TempDir::new("lexical-tail-cost");
    let mut settings = config(dir.path(), true);
    // Keep node maintenance outside this bounded measurement window.
    settings.lease_ttl_millis = 3_600_000;
    settings.lease_refresh_millis = Some(3_600_000);
    settings.meta.poll_millis = 3_600_000;
    settings.meta.probe_millis = 3_600_000;
    settings.janitor_every_millis = 3_600_000;
    settings.plugins.ism = false;
    settings.plugins.ad = false;
    settings.plugins.ml = false;
    settings.plugins.jobs = false;
    settings.plugins.scheduler_refresh_millis = 3_600_000;
    settings.store = StoreChoice::S3 {
        endpoint: server.endpoint(),
        bucket: "lexical".into(),
        region: "us-east-1".into(),
        access_key: "access".into(),
        secret_key: "secret".into(),
    };
    // Publish the fixture explicitly. The normal first-publish timer runs
    // even with refresh_interval=-1; it must not race a foreground budget.
    settings.refresh_visibility = "owner";
    settings.commit_checkpoint_millis = None;
    let node = start(&settings).unwrap();
    create(&node);
    for id in ["base", "delete"] {
        call(
            &node,
            "PUT",
            &format!("/lexical/_doc/{id}?refresh=true"),
            Some(json!({"text":"baseline"})),
        );
    }
    // Resume the normal freshness mode through its public setting.
    call(
        &node,
        "PUT",
        "/_cluster/settings",
        Some(json!({"persistent":{
            "serverless.search.refresh_visibility":"everywhere"
        }})),
    );
    assert_eq!(
        node.refresh_visibility(),
        Some(RefreshVisibility::Everywhere)
    );
    // Warm the committed terms, ids and stored source before the measured
    // WAL tail. This is a steady overlay budget, not a cold-open budget.
    assert_eq!(
        ids(&search(&node, json!({"ids":{"values":["base","delete"]}}))),
        ["base", "delete"]
    );
    assert_eq!(
        ids(&search(&node, json!({"match_phrase":{"text":"baseline"}}))),
        ["base", "delete"]
    );
    let seen = server.seen();
    assert!(
        seen.iter().any(|r| r.method == "PUT"
            && r.target.starts_with("/lexical/segments/")
            && r.target.ends_with("/manifest")),
        "the fixture has a published commit"
    );
    assert_eq!(puts(&server, "/lexical/cluster/config/transport-secret"), 1);

    let before = traffic(&server);
    let wal = puts(&server, "/lexical/nodelog/");
    let published = puts(&server, "/lexical/segments/");
    let body = concat!(
        "{\"index\":{\"_id\":\"a\"}}\n{\"text\":\"unpublished brown fox\"}\n",
        "{\"index\":{\"_id\":\"base\"}}\n{\"text\":\"replacement brown fox\"}\n",
        "{\"delete\":{\"_id\":\"delete\"}}\n",
    );
    let reply = support::request(node.addr(), "POST", "/lexical/_bulk", Some(body.as_bytes()));
    assert_eq!(reply.status, 200, "{}", reply.text());
    let reply: serde_json::Value = serde_json::from_str(&reply.text()).unwrap();
    assert_eq!(reply["errors"], false, "{reply}");
    let written = traffic(&server);
    assert_eq!(
        puts(&server, "/lexical/nodelog/"),
        wal.saturating_add(1),
        "exactly one node WAL window lands before acknowledgment"
    );
    assert_eq!(
        delta(&written, &before),
        Traffic {
            operations: [0, 0, 0, 1, 0, 0, 0],
            read: 0,
            written: 438,
        }
    );

    let started = Instant::now();
    loop {
        let result = search(&node, json!({"match_phrase":{"text":"brown fox"}}));
        if ids(&result) == ["a", "base"] {
            let hits = result["hits"]["hits"].as_array().unwrap();
            assert!(
                hits.iter()
                    .any(|h| h["_id"] == "a" && h["_source"]["text"] == "unpublished brown fox")
            );
            assert!(
                hits.iter()
                    .any(|h| h["_id"] == "base" && h["_source"]["text"] == "replacement brown fox")
            );
            break;
        }
        assert!(started.elapsed() < Duration::from_secs(5), "{result}");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(ids(&search(&node, json!({"match_phrase":{"text":"baseline"}}))).is_empty());
    for _ in 0..5 {
        assert_eq!(ids(&search(&node, json!({"match_all":{}}))), ["a", "base"]);
    }
    assert_eq!(
        traffic(&server),
        written,
        "tail visibility, source reads and old-id masking add zero requests/bytes"
    );
    assert_eq!(puts(&server, "/lexical/segments/"), published);
}
