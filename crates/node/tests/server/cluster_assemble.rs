//! docs/specs/node-cluster-routes: the settings and cat routes an assembled node always serves, and its health routes once a source is given.

#![cfg(all(feature = "reader", feature = "writer"))]

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_format::{NodeLogEpoch, ShardKey};
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_node::assemble::{Config, Running, Writer, assemble};
use oss_node::writer::Routes;
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};

struct Lease;

impl EpochLease for Lease {
    fn record(&self, _: &[NodeLogEpoch]) -> Result<(), Refusal> {
        Ok(())
    }
}

struct Admit;

impl ShardAdmission for Admit {
    fn admit(&self, _: &ShardKey, _: i64, _: u64) -> Result<(), Refusal> {
        Ok(())
    }
}

struct Local;

fn info() -> IndexInfo {
    IndexInfo {
        name: "docs".into(),
        uuid: "docs-uuid".into(),
        shards: 1,
        layout: None,
        partition_size: 1,
        routing_shards: 1,
        routing_required: false,
        write_block: Default::default(),
        read_block: false,
        split_max_bytes: None,
        min_copies: None,
        spare: None,
        copy_gate: None,
        quorum_logged: false,
        caps: oss_format::EngineCaps::HYBRID,
        default_pipeline: None,
        final_pipeline: None,
        merge: Default::default(),
    }
}

impl Routes for Local {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        (name == "docs").then(info)
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        Owner::Local
    }

    fn forward(&self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        Vec::new()
    }
}

pub(crate) fn budget(request_bodies: usize, open_indexes: usize) -> MemoryBudget {
    MemoryBudget::new(
        &BudgetConfig::new(512 << 20)
            .with_pool(Pool::RequestBodies, request_bodies)
            .and_then(|c| c.with_pool(Pool::OpenIndexes, open_indexes))
            .and_then(|c| c.with_pool(Pool::Transport, 8 << 20))
            .expect("fits"),
    )
}

pub(crate) fn config() -> Config {
    Config {
        publish_every: Duration::from_millis(10),
        publish_age_millis: 0,
        ..Config::new("", "node-1", [0; 6])
    }
}

pub(crate) fn writer(store: &Arc<Emulator>) -> Writer {
    let log =
        NodeLogStore::new(Arc::clone(store) as Arc<dyn BlobStore>, "", "node-1").expect("names");
    Writer {
        committer: Arc::new(NodeLogCommitter::new(
            log,
            7,
            Box::new(Arc::new(Lease)),
            Box::new(Arc::new(Admit)),
            CommitterConfig {
                window: Duration::from_millis(0),
                ..CommitterConfig::default()
            },
        )),
        routes: Arc::new(Local),
        opener: None,
        names: None,
        incarnation: None,
        buckets: None,
    }
}

pub(crate) fn call(r: &Running, method: &str, target: &str, body: Option<&str>) -> support::Reply {
    support::request(r.addr(), method, target, body.map(str::as_bytes))
}

use oss_coordinator::cluster::health::{HeadRead, IndexInput};
use oss_node::health_route::HealthSource;

struct Source;

impl HealthSource for Source {
    fn nodes(&self) -> Option<usize> {
        Some(2)
    }

    fn index(&self, name: &str) -> IndexInput {
        if name == "docs" {
            IndexInput::Shards(vec![(0, HeadRead::Owned { held: true })])
        } else {
            IndexInput::Missing
        }
    }

    fn members(&self) -> Option<Vec<oss_format::NodeLease>> {
        Some(vec![oss_format::NodeLease::new(
            "n1",
            "n1-e",
            "127.0.0.1:9300",
            i64::MAX,
        )])
    }
}

#[test]
fn the_settings_and_cat_routes_are_always_served_and_health_once_a_source_is_given() {
    let store = Arc::new(Emulator::new(1 << 28, 9));
    let budget = budget(256 << 20, 16 << 20);
    let build = || {
        assemble(
            &config(),
            Arc::clone(&store) as Arc<dyn BlobStore>,
            &budget,
            writer(&store),
        )
        .expect("assembles")
    };
    let serve = |node: oss_node::assemble::Assembled| {
        node.start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            support::server_config(),
            &budget,
        )
        .expect("starts")
    };
    let bare = serve(build());
    let put = call(
        &bare,
        "PUT",
        "/_cluster/settings",
        Some(r#"{"persistent":{"serverless.bucket":"auto"}}"#),
    );
    assert_eq!(put.status, 200, "{}", put.text());
    let read = call(&bare, "GET", "/_cluster/settings?flat_settings=true", None);
    assert!(
        read.text().contains(r#""serverless.bucket":"auto""#),
        "{}",
        read.text()
    );
    assert_eq!(call(&bare, "GET", "/_cat/indices", None).status, 200);
    // docs/specs/cat-indices-unloaded AC-1
    assert_eq!(
        call(
            &bare,
            "GET",
            "/_cat/indices?include_unloaded_segments=true",
            None
        )
        .status,
        200
    );
    assert_eq!(call(&bare, "GET", "/_list/indices", None).status, 200);
    assert_ne!(
        call(&bare, "GET", "/_cluster/health", None).status,
        200,
        "no source, no health route"
    );

    let healthy = serve(
        build()
            .with_health(
                Arc::new(Source),
                ("n1", "assembled", "127.0.0.1:9200".parse().expect("addr")),
                Default::default(),
                None,
            )
            .expect("registers"),
    );
    let help = call(&healthy, "GET", "/_cat", None);
    assert_eq!(help.status, 200, "{}", help.text());
    let path_list = help.text();
    for late in [
        "/_cat/health",
        "/_cat/nodes",
        "/_cat/cluster_manager",
        "/_cat/plugins",
    ] {
        assert!(
            path_list.lines().any(|entry| entry == late),
            "{late}: {path_list}"
        );
    }
    let health = call(&healthy, "GET", "/_cluster/health/docs", None);
    assert_eq!(health.status, 200, "{}", health.text());
    assert!(
        health.text().contains(r#""number_of_nodes":2"#),
        "{}",
        health.text()
    );
    assert!(health.text().contains(r#""cluster_name":"assembled""#));
    assert!(!health.text().contains("serverless_warnings"), "none given");
    let warned = serve(
        build()
            .with_health(
                Arc::new(Source),
                ("n1", "assembled", "127.0.0.1:9200".parse().expect("addr")),
                Default::default(),
                Some(Arc::new(Watched)),
            )
            .expect("registers"),
    );
    for path in ["/_cluster/health", "/_cluster/health/docs"] {
        let doc: serde_json::Value =
            serde_json::from_str(&call(&warned, "GET", path, None).text()).expect("json");
        assert_eq!(
            doc["serverless_warnings"]["shadowed"]["names"][0], "a",
            "{path}"
        );
        assert_eq!(
            doc["status"], "green",
            "{path}: warnings leave the status alone"
        );
    }
    let stats: serde_json::Value =
        serde_json::from_str(&call(&warned, "GET", "/_nodes/_local/stats", None).text())
            .expect("json");
    assert_eq!(stats["nodes"]["n1"]["serverless_unlisted"]["checks"], 3);
    let picked = call(
        &warned,
        "GET",
        "/_nodes/_local/stats/serverless_unlisted",
        None,
    )
    .text();
    assert!(picked.contains("\"serverless_unlisted\""), "{picked}");
    let other = call(&warned, "GET", "/_nodes/_local/stats/os", None).text();
    assert!(
        !other.contains("serverless_unlisted"),
        "another metric: {other}"
    );
    let plain = call(&healthy, "GET", "/_nodes/_local/stats", None).text();
    assert!(
        !plain.contains("serverless_unlisted"),
        "none given: {plain}"
    );
    assert_eq!(
        call(&healthy, "GET", "/_cat/health?ts=false", None).text(),
        "assembled green 2 2 false - - 0 0 0 0 - 100.0%\n"
    );
    assert_eq!(
        call(&healthy, "GET", "/_cluster/health/zzz", None).status,
        404
    );
    let plugins = call(&healthy, "GET", "/_cat/plugins?h=id,c", None).text();
    assert!(
        plugins.lines().any(|l| l.starts_with("n1 opensearch-")),
        "the assembled node's built-ins: {plugins}"
    );
    // docs/specs/nodes-info-sections AC-5: the same built-ins `_cat/plugins` lists.
    let info: serde_json::Value =
        serde_json::from_str(&call(&healthy, "GET", "/_nodes/_local/plugins", None).text())
            .expect("JSON");
    let named: Vec<&str> = info["nodes"]["n1"]["plugins"]
        .as_array()
        .unwrap_or_else(|| panic!("plugins: {info}"))
        .iter()
        .map(|p| p["name"].as_str().expect("name"))
        .collect();
    assert!(!named.is_empty(), "{info}");
    assert!(
        named.iter().all(|n| n.starts_with("opensearch-")),
        "{named:?}"
    );
    for name in &named {
        assert!(
            plugins.lines().any(|l| l == format!("n1 {name}")),
            "{name}: {plugins}"
        );
    }
    assert_eq!(named.len(), plugins.lines().count(), "{named:?} {plugins}");
    // docs/specs/alerting-cluster-health: a monitor's CLUSTER_HEALTH input
    // reads the source the health routes were registered over.
    let monitor = r#"{"name":"h","enabled":false,"schedule":{"period":{"interval":5,"unit":"MINUTES"}},
        "inputs":[{"uri":{"api_type":"CLUSTER_HEALTH","path":"_cluster/health/","path_params":"","url":"x"}}],
        "triggers":[]}"#;
    let ran = call(
        &healthy,
        "POST",
        "/_plugins/_alerting/monitors/_execute?dryrun=true",
        Some(monitor),
    );
    assert_eq!(ran.status, 200, "{}", ran.text());
    assert!(
        ran.text().contains(r#""number_of_nodes":2"#),
        "{}",
        ran.text()
    );
}

/// A route node's check that warns of one shadowed name and has run three.
struct Watched;

impl oss_node::plugin_gates::StockWatch for Watched {
    fn warnings(&self) -> Option<String> {
        Some(r#"{"shadowed":{"count":1,"names":["a"]}}"#.to_owned())
    }

    fn stats(&self) -> Option<String> {
        Some(r#"{"owning":true,"checks":3}"#.to_owned())
    }
}
