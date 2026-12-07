//! Replays the search fixtures whole (create the index, bulk the documents,
//! search) against an assembled node that indexes them itself, over HTTP,
//! on the in-process emulator.

// ARITH: test sizes are small; an overflow panics the test, which fails it
// as it should.
#![allow(clippy::arithmetic_side_effects, clippy::disallowed_methods)]

mod support;

use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use oss_blob::{BlobStore, Emulator};
use oss_cluster::heads::ShardHeadStore;
use oss_cluster::{LeaseConfig, LivenessOracle, Membership, SystemClock};
use oss_compat::{
    Fixture, Request, Response, StepOutcome, Target, TargetError, load_dir, run_suite,
};
use oss_format::NodeLease;
use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_meta::{DeleteMode, DescriptorStore};
use oss_node::assemble::{Config, Writer, assemble};
use oss_node::descriptor_routes::DescriptorRoutes;
use oss_node::writer::{
    DescriptorIncarnation, HeadAdmission, HeadOpener, MembershipLeaseWrite, ShardNames,
};
use oss_rest::ServerConfig;
use oss_writer::log::{CommitterConfig, LeaseKeeper, NodeLogCommitter, NodeLogStore};
use support::HttpTarget;

/// The replayed administrator's password.
const ADMIN_PASSWORD: &str = "Str0ng!Pass-9x";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures")
}

/// The node as OpenSearch's clients see it. With the last field set, the
/// hits of an unsorted search that returns every match are listed by
/// _id (see geo::by_id).
struct Shell(HttpTarget, Option<String>, bool);

impl Target for Shell {
    fn send(&mut self, request: &Request) -> Result<Response, TargetError> {
        // `index.knn` cannot be given at create yet: the node's
        // `serverless.knn.enabled` stands for it, so the replay leaves it out.
        let mut sent = request.clone();
        if sent.auth.is_none() {
            sent.auth.clone_from(&self.1);
        }
        if let oss_compat::Body::Json(body) = &mut sent.body
            && let Some(settings) = body.get_mut("settings").and_then(|s| s.as_object_mut())
        {
            settings.remove("index.knn");
        }
        let request = &sent;
        let mut response = self.0.send(request)?;
        if self.2 && request.path.ends_with("/_search") {
            geo::by_id(request, &mut response);
        }
        Ok(response)
    }
}

/// A writer for node `node-1` over `store`: its log, heads, membership and
/// the opener that takes a shard on its first write.
fn writer(store: &Arc<Emulator>) -> Writer {
    let dynstore: Arc<dyn BlobStore> = store.clone();
    let clock = Arc::new(SystemClock);
    let membership = Arc::new(
        Membership::new(
            Arc::clone(&dynstore),
            "",
            clock.clone(),
            LeaseConfig {
                ttl_millis: 30_000,
                max_members: 16,
                conditional_deletes: false,
            },
        )
        .expect("membership"),
    );
    let mut lease = NodeLease::new("node-1", "e1", "a1", 0);
    lease.set_roles(["ingest".to_owned()]);
    membership.renew(&lease).expect("enrolled");
    let descriptors = Arc::new(
        DescriptorStore::new(Arc::clone(&dynstore), "", DeleteMode::Tombstone)
            .expect("descriptors"),
    );
    let heads = Arc::new(
        ShardHeadStore::new(
            Arc::clone(&dynstore),
            "",
            clock,
            30_000,
            Arc::new(LivenessOracle::new(Arc::clone(&membership))),
        )
        .expect("heads"),
    );
    let log = NodeLogStore::new(Arc::clone(&dynstore), "", "node-1").expect("names");
    let names = Arc::new(ShardNames::default());
    let keeper = Arc::new(LeaseKeeper::new(
        Box::new(MembershipLeaseWrite::new(Arc::clone(&membership), lease)),
        log.clone(),
        Vec::new(),
    ));
    let committer = Arc::new(NodeLogCommitter::new(
        log,
        1,
        Box::new(Arc::clone(&keeper)),
        Box::new(HeadAdmission::new(
            Arc::clone(&heads),
            Arc::clone(&names),
            "node-1",
            "e1",
        )),
        CommitterConfig {
            window: Duration::ZERO,
            ..CommitterConfig::default()
        },
    ));
    Writer {
        committer,
        routes: Arc::new(DescriptorRoutes::new(
            DescriptorStore::new(Arc::clone(&dynstore), "", DeleteMode::Tombstone).expect("names"),
            1 << 16,
        )),
        names: Some(names),
        incarnation: Some((
            Arc::new(DescriptorIncarnation::new(Arc::clone(&descriptors))),
            Duration::from_secs(600),
        )),
        buckets: None,
        opener: Some(Arc::new(HeadOpener::new(
            heads,
            descriptors,
            dynstore,
            "",
            "node-1",
            "e1",
            1 << 16,
        ))),
    }
}

/// Replays `fixture` against a fresh assembled node; the steps that differ.
fn replay(fixture: Fixture) -> Vec<String> {
    replay_with(fixture, false)
}

/// [`replay`] with the k-NN index setting on or off.
fn replay_with(fixture: Fixture, knn: bool) -> Vec<String> {
    replay_full(fixture, knn, false, false)
}

/// [`replay`] with the k-NN index setting, the security API and nested
/// objects on or off.
fn replay_full(fixture: Fixture, knn: bool, security: bool, nested: bool) -> Vec<String> {
    replay_geo(fixture, knn, security, nested, false)
}

/// [`replay_full`] with `geo_point` fields accepted on or off.
fn replay_geo(fixture: Fixture, knn: bool, security: bool, nested: bool, geo: bool) -> Vec<String> {
    let fixtures = vec![fixture];
    with_assembled(knn, security, nested, geo, |raw| {
        let mut target = Shell(
            raw,
            security.then(|| format!("admin:{ADMIN_PASSWORD}")),
            geo,
        );
        let report = run_suite(&mut target, &fixtures);
        let failed: Vec<String> = report
            .fixtures
            .iter()
            .flat_map(|f| {
                f.steps
                    .iter()
                    .filter(|s| s.outcome != StepOutcome::Passed)
                    .map(move |s| format!("{} / {}: {:?}", f.name, s.name, s.outcome))
            })
            .collect();
        failed
    })
}

/// A raw HTTP target over the same assembled fixture used by the replays.
/// The callback runs while the server, store and budget remain held.
fn with_assembled<R>(
    knn: bool,
    security: bool,
    nested: bool,
    geo: bool,
    call: impl FnOnce(HttpTarget) -> R,
) -> R {
    let store = Arc::new(Emulator::new(1 << 28, 9));
    let budget = MemoryBudget::new(
        &BudgetConfig::new(256 << 20)
            .with_pool(Pool::RequestBodies, 112 << 20)
            .and_then(|c| c.with_pool(Pool::OpenIndexes, 32 << 20))
            .and_then(|c| c.with_pool(Pool::Transport, 8 << 20))
            .expect("fits"),
    );
    let config = Config {
        publish_every: Duration::from_millis(10),
        publish_age_millis: 0,
        geo,
        security,
        security_admin: security.then(|| {
            (
                "admin".to_owned(),
                bcrypt::hash(ADMIN_PASSWORD, 4).expect("hashes"),
            )
        }),
        security_bcrypt_cost: 4,
        ..Config::new("", "node-1", [0; 6])
    };
    oss_node::plugin_gates::PluginGates::set(&config.live.search_pipelines, true);
    oss_node::plugin_gates::PluginGates::set(&config.live.knn, knn);
    oss_node::plugin_gates::PluginGates::set(&config.live.nested, nested);
    let node = assemble(
        &config,
        Arc::clone(&store) as Arc<dyn BlobStore>,
        &budget,
        writer(&store),
    )
    .expect("assembles");
    let running = node
        .start(
            TcpListener::bind("127.0.0.1:0").expect("binds"),
            ServerConfig {
                workers: 2,
                max_connections: 8,
                body_buffers: 2,
                ..ServerConfig::default()
            },
            &budget,
        )
        .expect("starts");
    call(HttpTarget {
        addr: running.addr(),
    })
}

#[test]
fn mapped_core_analyzers_match_stock_analysis_and_refreshed_searches() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/lexical-core"))
        .expect("recorded fixtures")
        .into_iter()
        .map(|(_, fixture)| fixture)
        .collect();
    assert_eq!(fixtures.len(), 1);
    assert_eq!(fixtures[0].steps.len(), 62);
    let server = oss_blob::emulator::http::S3Server::start(
        Arc::new(Emulator::new(1 << 28, 9)),
        "lexical",
        "us-east-1",
        oss_blob::s3::sigv4::Credentials::new("a", "s"),
    )
    .expect("emulator");
    let endpoint = server.endpoint();
    let config = oss_node::boot::NodeConfig::from_lookup(|key| {
        Some(
            match key {
                "OSS_NODE_ID" => "lexical",
                "OSS_STORE" => "s3",
                "OSS_S3_ENDPOINT" => endpoint.as_str(),
                "OSS_S3_BUCKET" => "lexical",
                "OSS_S3_REGION" => "us-east-1",
                "OSS_S3_ACCESS_KEY" => "a",
                "OSS_S3_SECRET_KEY" => "s",
                "OSS_HTTP_ADDR" | "OSS_TRANSPORT_ADDR" => "127.0.0.1:0",
                "OSS_TAIL_OVERLAY" => "false",
                _ => return None,
            }
            .to_owned(),
        )
    })
    .expect("config");
    let node = oss_node::boot::start(&config).expect("booted node");
    let report = run_suite(&mut HttpTarget { addr: node.addr() }, &fixtures);
    assert!(report.passed(), "{report}");
}

#[test]
fn an_assembled_node_answers_every_search_fixture_as_stock_opensearch_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/search"))
        .expect("fixtures load")
        .into_iter()
        .map(|(_, f)| f)
        .map(|mut f| {
            support::normalise_columns(&mut f);
            f
        })
        .collect();
    assert!(fixtures.len() >= 7);
    let failed: Vec<String> = fixtures.into_iter().flat_map(replay).collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn an_assembled_node_answers_every_breadth_fixture_as_stock_opensearch_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/search-breadth"))
        .expect("fixtures load")
        .into_iter()
        .map(|(_, f)| f)
        .map(|mut f| {
            support::normalise_columns(&mut f);
            f
        })
        .collect();
    assert_eq!(
        fixtures.len(),
        3,
        "a query, a bucket aggregation and a size 0 aggregation fixture"
    );
    let failed: Vec<String> = fixtures.into_iter().flat_map(replay).collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn an_assembled_node_answers_every_recorded_gap_as_stock_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/search-breadth-gaps"))
        .expect("fixtures load")
        .into_iter()
        .map(|(_, f)| f)
        .map(|mut f| {
            support::normalise_columns(&mut f);
            f
        })
        .collect();
    assert_eq!(
        fixtures.len(),
        2,
        "a query and a bucket aggregation fixture"
    );
    let failed: Vec<String> = fixtures.into_iter().flat_map(replay).collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn an_assembled_node_answers_every_metric_fixture_as_stock_opensearch_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/search-metrics"))
        .expect("fixtures load")
        .into_iter()
        .map(|(_, f)| f)
        .map(|mut f| {
            support::normalise_columns(&mut f);
            f
        })
        .collect();
    assert_eq!(fixtures.len(), 1, "an extended_stats fixture");
    let failed: Vec<String> = fixtures.into_iter().flat_map(replay).collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[path = "node_cluster/geo.rs"]
mod geo;
#[path = "node_cluster/hybrid.rs"]
mod hybrid;
#[path = "node_cluster/knn_admin.rs"]
mod knn_admin;
#[path = "node_cluster/knn_faiss_admission.rs"]
mod knn_faiss_admission;
#[path = "node_cluster/knn_nested.rs"]
mod knn_nested;
#[path = "node_cluster/security.rs"]
mod security;

#[test]
fn an_assembled_node_answers_every_nested_fixture_as_stock_opensearch_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/nested-search"))
        .expect("fixtures load")
        .into_iter()
        .map(|(_, f)| f)
        .map(|mut f| {
            support::normalise_columns(&mut f);
            f
        })
        .collect();
    assert_eq!(
        fixtures.len(),
        4,
        "a query, an aggregation, a named-query and a terms order fixture"
    );
    let failed: Vec<String> = fixtures
        .into_iter()
        .flat_map(|f| replay_full(f, false, false, true))
        .collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

#[test]
fn an_assembled_node_answers_every_knn_search_fixture_as_the_stock_plugin_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/knn-search"))
        .expect("fixtures load")
        .into_iter()
        .filter(|(_, f)| f.name.starts_with("knn "))
        .map(|(_, f)| f)
        .map(|mut f| {
            support::normalise_columns(&mut f);
            f
        })
        .collect();
    assert_eq!(fixtures.len(), 6, "a search and a radial fixture a space");
    let failed: Vec<String> = fixtures
        .into_iter()
        .flat_map(|f| replay_with(f, true))
        .collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}

/// Steps of the notifications recording this node answers differently on
/// purpose; each is covered by its own test in `crates/node/tests/server`.
/// A send to the recorder's own loopback webhook is refused by this node's
/// egress guard (ADR 0081), and email and SNS sends are not served yet.
const NOTIFICATIONS_SKIPPED: &[&str] = &[
    "test send 200",
    "test send 201",
    "test send to 404",
    "test send to 500",
    "test send to redirect",
    "test send to refused port",
    "test send email group",
    "test send POST",
];

#[test]
fn an_assembled_node_answers_every_notifications_fixture_as_the_stock_plugin_did() {
    let fixtures: Vec<Fixture> = load_dir(&root().join("compat/notifications"))
        .expect("fixtures load")
        .into_iter()
        .map(|(_, mut f)| {
            f.steps
                .retain(|step| !NOTIFICATIONS_SKIPPED.contains(&step.name.as_str()));
            f
        })
        .collect();
    assert!(!fixtures.is_empty());
    let failed: Vec<String> = fixtures.into_iter().flat_map(replay).collect();
    assert!(
        failed.is_empty(),
        "{} differ:\n{}",
        failed.len(),
        failed.join("\n")
    );
}
