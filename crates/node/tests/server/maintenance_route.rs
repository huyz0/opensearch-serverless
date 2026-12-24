//! docs/specs/index-maintenance: `_flush`, `_forcemerge` and `_cache/clear`
//! answer stock's `_shards` body and touch no shard and no store.

use crate::support;

use std::net::TcpListener;
use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_format::{NodeLogEpoch, ShardKey};
use oss_mem::MemoryBudget;
use oss_node::maintenance_route::{MaintenanceService, routes};
use oss_node::writer::{Routes, WriterRole};
use oss_rest::{Router, Server};
use oss_writer::bulk::{IndexInfo, ItemResult, Owner, Planned};
use oss_writer::log::{
    CommitterConfig, EpochLease, NodeLogCommitter, NodeLogStore, Refusal, ShardAdmission,
};
use serde_json::{Value, json};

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

/// One index, `wide`, of three shards; asking any shard's owner fails the test.
struct Cluster;

impl Routes for Cluster {
    fn index(&self, name: &str) -> Option<IndexInfo> {
        (name == "wide").then(|| IndexInfo {
            name: "wide".into(),
            uuid: "wide-uuid".into(),
            shards: 3,
            layout: None,
            partition_size: 1,
            routing_shards: 3,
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
        })
    }

    fn owner(&self, _: &IndexInfo, _: u32) -> Owner {
        unreachable!("no shard is touched")
    }

    fn forward(&self, _: &str, _: &IndexInfo, _: u32, _: &[Planned<'_>]) -> Vec<ItemResult> {
        unreachable!("no write is forwarded")
    }
}

fn serve() -> (Server, Arc<Emulator>) {
    let store = Arc::new(Emulator::new(1 << 20, 7));
    let log =
        NodeLogStore::new(Arc::clone(&store) as Arc<dyn BlobStore>, "", "node-1").expect("names");
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        7,
        Box::new(Arc::new(Lease)),
        Box::new(Arc::new(Admit)),
        CommitterConfig {
            window: Duration::from_millis(0),
            ..CommitterConfig::default()
        },
    ));
    let role = Arc::new(WriterRole::new(committer, Arc::new(Cluster)));
    let router = routes(Router::new(), Arc::new(MaintenanceService::new(role))).expect("routes");
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("binds"),
        support::server_config(),
        router,
        &MemoryBudget::new(&support::budget_config()),
    )
    .expect("starts");
    (server, store)
}

fn call(server: &Server, method: &str, target: &str) -> (u16, Value) {
    let r = support::request(server.local_addr(), method, target, None);
    let v = serde_json::from_slice(&r.body).unwrap_or_else(|e| panic!("{e}: {}", r.text()));
    (r.status, v)
}

#[test]
fn each_maintenance_call_answers_the_index_shards_and_does_nothing() {
    let (server, store) = serve();
    let before = store.object_count();
    let all = json!({"_shards": {"total": 3, "successful": 3, "failed": 0}});
    for (method, target) in [
        ("POST", "/wide/_flush"),
        ("GET", "/wide/_flush?force=true&wait_if_ongoing=true"),
        ("POST", "/wide/_forcemerge"),
        ("POST", "/wide/_forcemerge?max_num_segments=1&flush=false"),
        ("POST", "/wide/_forcemerge?only_expunge_deletes=true"),
        (
            "POST",
            "/wide/_forcemerge?max_num_segments=0&only_expunge_deletes",
        ),
        (
            "POST",
            "/wide/_forcemerge?max_num_segments=-2&only_expunge_deletes=true",
        ),
        (
            "POST",
            "/wide/_forcemerge?wait_for_completion=false&primary_only=false",
        ),
        ("POST", "/wide/_cache/clear"),
        (
            "POST",
            "/wide/_cache/clear?query=true&fielddata=true&request=true&fields=a",
        ),
    ] {
        assert_eq!(
            call(&server, method, target),
            (200, all.clone()),
            "{method} {target}"
        );
    }
    let none = json!({"_shards": {"total": 0, "successful": 0, "failed": 0}});
    assert_eq!(call(&server, "POST", "/_cache/clear"), (200, none));
    for target in ["/nope/_flush", "/nope/_forcemerge", "/nope/_cache/clear"] {
        let (status, v) = call(&server, "POST", target);
        assert_eq!(status, 404, "{target}: {v}");
        assert_eq!(v["error"]["type"], "index_not_found_exception", "{v}");
    }
    assert_eq!(store.object_count(), before, "no blob written");
    server.shutdown();
}

#[test]
fn a_parameter_stock_cannot_parse_and_the_index_less_forms_are_refused() {
    let (server, _) = serve();
    for (target, reason) in [
        (
            "/wide/_forcemerge?max_num_segments=x",
            "Failed to parse int parameter [max_num_segments] with value [x]",
        ),
        (
            "/wide/_forcemerge?flush=yes",
            "Failed to parse value [yes] as only [true] or [false] are allowed.",
        ),
        (
            "/wide/_flush?force=1",
            "Failed to parse value [1] as only [true] or [false] are allowed.",
        ),
        (
            "/wide/_cache/clear?query=no",
            "Failed to parse value [no] as only [true] or [false] are allowed.",
        ),
    ] {
        let (status, v) = call(&server, "POST", target);
        assert_eq!(status, 400, "{target}: {v}");
        assert_eq!(v["error"]["reason"], reason, "{target}");
    }
    let (status, v) = call(&server, "POST", "/wide/_flush?nope=1");
    assert_eq!(status, 400, "{v}");
    for (method, target) in [
        ("POST", "/_flush"),
        ("GET", "/_flush"),
        ("POST", "/_forcemerge"),
    ] {
        let (status, v) = call(&server, method, target);
        assert_eq!(status, 501, "{method} {target}: {v}");
        assert_eq!(v["error"]["type"], "not_implemented", "{v}");
    }
    server.shutdown();
}
