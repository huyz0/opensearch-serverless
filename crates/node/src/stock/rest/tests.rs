use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use oss_mem::{BudgetConfig, MemoryBudget, Pool};
use oss_rest::{Request, Response, RestError, Server, ServerConfig};

use super::super::committed::Committed;
use super::health::compute::tests::recorded;
use super::upstreams::Upstreams;
use super::{Forward, Front, Waiters, router};

/// A forward that answers `forwarded`, counts its calls and keeps each
/// body it was given in place of the request's, and each probe; a probe is
/// answered as `.3` says, Java's refusal of the probe key when unset.
#[derive(Default)]
pub(super) struct Counting(
    pub(super) AtomicUsize,
    pub(super) Mutex<Vec<Vec<u8>>>,
    pub(super) Mutex<Vec<Vec<u8>>>,
    pub(super) Mutex<Option<(u16, String)>>,
    pub(super) Mutex<Vec<Option<String>>>,
);

/// Java 3.10.0's answer to a probe it authorized, as the rig recorded it.
pub(super) const PROBE_REFUSED: &str = r#"{"error":{"root_cause":[{"type":"settings_exception","reason":"unknown setting [index.~serverless.authorize_only] please check that any required plugins are installed, or check the breaking changes documentation for removed settings"}],"type":"settings_exception","reason":"unknown setting [index.~serverless.authorize_only] please check that any required plugins are installed, or check the breaking changes documentation for removed settings"},"status":400}"#;

impl Forward for Counting {
    fn forward(&self, req: &mut Request<'_>, resp: &mut Response<'_>) -> Result<(), RestError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        // As a relay would, it reads what is left of the body.
        while req.body().next_chunk()?.is_some() {}
        resp.send(200, "text/plain", b"forwarded")
    }

    fn forward_after(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        read: Vec<u8>,
    ) -> Result<(), RestError> {
        self.1.lock().expect("bodies").push(read);
        self.forward(req, resp)
    }

    fn forward_made(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        _: usize,
        make: super::Make<'_>,
    ) -> Result<(), RestError> {
        let body = make()?;
        self.1.lock().expect("bodies").push(body);
        self.forward(req, resp)
    }

    fn forward_probed(
        &self,
        req: &mut Request<'_>,
        resp: &mut Response<'_>,
        _: usize,
        prepare: super::Prepare<'_>,
    ) -> Result<(), RestError> {
        let probed = prepare()?;
        self.2.lock().expect("probes").push(probed.probe.clone());
        self.4.lock().expect("firsts").push(probed.first.clone());
        let (status, text) = self
            .3
            .lock()
            .expect("answer")
            .clone()
            .unwrap_or_else(|| (400, PROBE_REFUSED.to_owned()));
        if !(probed.passed)(status, text.as_bytes()) {
            self.0.fetch_add(1, Ordering::SeqCst);
            while req.body().next_chunk()?.is_some() {}
            return resp.send(status, "application/json", text.as_bytes());
        }
        let body = (probed.then)()?;
        self.1.lock().expect("bodies").push(body);
        self.forward(req, resp)
    }
}

pub(super) struct Rig {
    pub(super) server: Server,
    pub(super) committed: Arc<Committed>,
    pub(super) forwarded: Arc<Counting>,
    pub(super) upstreams: Arc<Upstreams>,
}

fn rig() -> Rig {
    rig_on(true)
}

fn rig_on(loopback: bool) -> Rig {
    rig_with(loopback, None)
}

/// A front on a loopback or other listener, writing records to `records`.
pub(super) fn rig_with(
    loopback: bool,
    records: Option<Arc<dyn super::super::catalog::settings::RecordStore>>,
) -> Rig {
    let committed = Arc::new(Committed::default());
    let forwarded = Arc::new(Counting::default());
    let upstreams = Arc::new(Upstreams::default());
    let front = Arc::new(Front {
        committed: Arc::clone(&committed),
        forward: Arc::clone(&forwarded) as Arc<dyn Forward>,
        waiters: Waiters::new(2),
        upstreams: Arc::clone(&upstreams),
        loopback,
        records,
        creates: Waiters::named(1, "index creates"),
    });
    let budget = MemoryBudget::new(
        &BudgetConfig::new(64 << 20)
            .with_pool(Pool::RequestBodies, 64 << 20)
            .expect("bodies"),
    );
    let config = ServerConfig {
        workers: 4,
        max_connections: 8,
        body_buffers: 4,
        ..ServerConfig::default()
    };
    let server = Server::start(
        TcpListener::bind("127.0.0.1:0").expect("listener"),
        config,
        router(&front).expect("routes"),
        &budget,
    )
    .expect("server");
    Rig {
        server,
        committed,
        forwarded,
        upstreams,
    }
}

fn get(rig: &Rig, path: &str) -> (u16, String) {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .build()
        .into();
    let mut answer = agent
        .get(format!("http://{}{path}", rig.server.local_addr()))
        .call()
        .expect("answer");
    let status = answer.status().as_u16();
    (status, answer.body_mut().read_to_string().expect("body"))
}

fn json(body: &str) -> serde_json::Value {
    serde_json::from_str(body).unwrap_or_else(|e| panic!("{e}: {body}"))
}

#[test]
fn health_without_local_is_forwarded() {
    let rig = rig();
    assert_eq!(get(&rig, "/_cluster/health"), (200, "forwarded".to_owned()));
    assert_eq!(
        get(&rig, "/_cluster/health/logs?local=false").1,
        "forwarded"
    );
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 2);
}

#[test]
fn local_health_reads_the_applied_state_field_for_field() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(16));
    let (status, body) = get(&rig, "/_cluster/health?local=true&human");
    assert_eq!(status, 200);
    assert_eq!(
        body,
        concat!(
            r#"{"cluster_name":"fixtures-mn","status":"yellow","timed_out":false,"#,
            r#""number_of_nodes":3,"number_of_data_nodes":3,"discovered_master":true,"#,
            r#""discovered_cluster_manager":true,"active_primary_shards":2,"active_shards":4,"#,
            r#""relocating_shards":0,"initializing_shards":1,"unassigned_shards":1,"#,
            r#""delayed_unassigned_shards":0,"number_of_pending_tasks":0,"#,
            r#""number_of_in_flight_fetch":0,"task_max_waiting_in_queue":"0s","#,
            r#""task_max_waiting_in_queue_millis":0,"active_shards_percent":"66.7%","#,
            r#""active_shards_percent_as_number":66.66666666666666}"#
        )
    );
    assert_eq!(
        rig.forwarded.0.load(Ordering::SeqCst),
        0,
        "a local read is never forwarded"
    );
}

#[test]
fn the_shards_level_lists_every_shard_of_the_index_asked_for() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(30));
    let (status, body) = get(&rig, "/_cluster/health/broken?local&level=shards");
    assert_eq!(status, 200);
    let v = json(&body);
    assert_eq!(v["status"], "red");
    assert_eq!(
        v["indices"]["broken"]["shards"]["0"]["primary_active"],
        false
    );
    assert!(v["indices"].get("logs").is_none());
}

#[test]
fn a_wait_ends_when_a_commit_meets_it() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(16));
    let later = Arc::clone(&rig.committed);
    let publisher = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(200));
        super::view::publish(&later, recorded(19));
    });
    let started = Instant::now();
    let (status, body) = get(
        &rig,
        "/_cluster/health?local=true&wait_for_status=green&timeout=20s",
    );
    publisher.join().expect("publisher");
    assert_eq!(status, 200);
    assert_eq!(json(&body)["status"], "green");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_wait_not_met_times_out_with_408_and_the_last_state() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(30));
    let (status, body) = get(
        &rig,
        "/_cluster/health?local=true&wait_for_status=yellow&timeout=100ms",
    );
    assert_eq!(status, 408);
    let v = json(&body);
    assert_eq!(
        (v["status"].as_str(), v["timed_out"].as_bool()),
        (Some("red"), Some(true))
    );
}

#[test]
fn a_missing_index_is_red_and_waits_out_the_timeout() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(9));
    let (status, body) = get(&rig, "/_cluster/health/nope?local=true&timeout=0s");
    assert_eq!(status, 408);
    assert_eq!(json(&body)["status"], "red");
}

#[test]
fn what_this_node_does_not_resolve_locally_is_refused_by_name() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(19));
    for (path, named) in [
        ("/_cluster/health/lo*?local=true", "lo*"),
        ("/_cluster/health/ro?local=true", "an alias"),
        (
            "/_cluster/health?local=true&level=awareness_attributes",
            "awareness_attributes",
        ),
        (
            "/_cluster/health?local=true&expand_wildcards=all",
            "expand_wildcards",
        ),
    ] {
        let (status, body) = get(&rig, path);
        assert_eq!(status, 400, "{path}");
        assert!(body.contains(named), "{path}: {body}");
    }
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 0);
}

#[test]
fn values_java_refuses_are_refused_with_javas_reason() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(9));
    for (path, reason) in [
        (
            "/_cluster/health?local=maybe",
            "Failed to parse value [maybe] as only [true] or [false] are allowed.",
        ),
        (
            "/_cluster/health?local=true&wait_for_status=blue",
            "No enum constant org.opensearch.cluster.health.ClusterHealthStatus.BLUE",
        ),
        (
            "/_cluster/health?local=true&wait_for_active_shards=x",
            "cannot parse ActiveShardCount[x]",
        ),
        (
            "/_cluster/health?local=true&wait_for_relocating_shards=0",
            "wait_for_relocating_shards has been removed",
        ),
        ("/_cluster/health?local=true&bogus=1", "bogus"),
    ] {
        let (status, body) = get(&rig, path);
        assert_eq!(status, 400, "{path}");
        assert!(body.contains(reason), "{path}: {body}");
    }
}

#[test]
fn wait_for_nodes_and_active_shards_count_as_java_counts_them() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(9));
    for (query, met) in [
        ("wait_for_nodes=3", true),
        ("wait_for_nodes=%3E%3D3", true),
        ("wait_for_nodes=gt(3)", false),
        ("wait_for_nodes=le(2)", false),
        ("wait_for_active_shards=4", true),
        ("wait_for_active_shards=5", false),
        ("wait_for_active_shards=all", true),
        ("wait_for_no_initializing_shards=true", true),
    ] {
        let (status, _) = get(
            &rig,
            &format!("/_cluster/health?local=true&timeout=0s&{query}"),
        );
        assert_eq!(status == 200, met, "{query}");
    }
}

#[test]
fn ensure_node_weighed_in_needs_a_manager() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(50));
    let (status, body) = get(
        &rig,
        "/_cluster/health?local=true&ensure_node_weighed_in=true",
    );
    assert_eq!(status, 503);
    assert!(
        body.contains("cluster_manager_not_discovered_exception"),
        "{body}"
    );
    // Java checks the manager only when the timeout is not zero.
    let (status, body) = get(
        &rig,
        "/_cluster/health?local=true&ensure_node_weighed_in=true&timeout=0s",
    );
    assert_eq!(status, 200, "{body}");
    assert!(body.contains(r#""status":"red""#), "{body}");
}

#[test]
fn cluster_state_without_local_is_forwarded_and_local_reads_the_applied_state() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(16));
    assert_eq!(get(&rig, "/_cluster/state/version").1, "forwarded");
    let (status, body) = get(&rig, "/_cluster/state/version,master_node?local=true");
    assert_eq!(status, 200);
    assert_eq!(
        body,
        concat!(
            r#"{"cluster_name":"fixtures-mn","cluster_uuid":"1WRWLZ4XRAe2wqw_PCHgMw","version":16,"#,
            r#""state_uuid":"igiG6WhGT5OE4-ZApDAxNg","master_node":"naLJ655uRvW_ynUdVt_dRA"}"#
        )
    );
    let (status, body) = get(&rig, "/_cluster/state/routing_table/logs?local");
    assert_eq!(status, 200);
    let routing = &json(&body)["routing_table"]["indices"];
    assert_eq!(routing.as_object().map(|o| o.len()), Some(1), "{body}");
    assert!(routing["logs"]["shards"]["1"].is_array(), "{body}");
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 1);
}

#[test]
fn a_local_cluster_state_with_metadata_is_refused_by_name_never_forwarded() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(16));
    for path in [
        "/_cluster/state?local=true",
        "/_cluster/state/_all?local=true",
        "/_cluster/state/nodes,metadata?local=true",
        "/_cluster/state/routing_table/logs?local=true&expand_wildcards=all",
        "/_cluster/state/routing_table/log*?local=true",
    ] {
        let (status, body) = get(&rig, path);
        assert_eq!(status, 400, "{path}: {body}");
        assert!(
            body.contains("illegal_argument_exception"),
            "{path}: {body}"
        );
    }
    assert!(
        get(&rig, "/_cluster/state?local=true")
            .1
            .contains("[metadata]")
    );
    assert_eq!(rig.forwarded.0.load(Ordering::SeqCst), 0);
    let (status, body) = get(
        &rig,
        "/_cluster/state/version?local=true&wait_for_metadata_version=x",
    );
    assert_eq!(
        (status, body.contains("wait_for_metadata_version")),
        (400, true),
        "{body}"
    );
}

#[test]
fn a_member_with_no_state_yet_answers_503_named_at_once() {
    let rig = rig();
    let started = Instant::now();
    for path in [
        "/_cluster/state/version?local=true",
        "/_cluster/health?local=true&wait_for_status=green&timeout=30s",
    ] {
        let (status, body) = get(&rig, path);
        assert_eq!(status, 503, "{path}: {body}");
        assert!(body.contains("cluster_block_exception"), "{path}: {body}");
    }
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn waits_past_the_bound_are_refused_with_429_not_queued() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(30));
    let addr = rig.server.local_addr();
    // The rig allows two waits at once.
    let waiting: Vec<_> = (0..2)
        .map(|_| {
            std::thread::spawn(move || {
                let agent: ureq::Agent = ureq::Agent::config_builder()
                    .http_status_as_error(false)
                    .build()
                    .into();
                agent
                    .get(format!(
                        "http://{addr}/_cluster/health?local=true&wait_for_status=green&timeout=3s"
                    ))
                    .call()
                    .map(|a| a.status().as_u16())
                    .ok()
            })
        })
        .collect();
    std::thread::sleep(Duration::from_millis(500));
    let (status, body) = get(
        &rig,
        "/_cluster/health?local=true&wait_for_status=green&timeout=3s",
    );
    assert_eq!(status, 429, "{body}");
    assert!(body.contains("rejected_execution_exception"), "{body}");
    // A read that need not wait still answers.
    assert_eq!(get(&rig, "/_cluster/health?local=true").0, 200);
    for w in waiting {
        assert_eq!(w.join().ok().flatten(), Some(408));
    }
}

#[test]
fn manager_timeouts_are_checked_as_java_checks_them() {
    let rig = rig();
    super::view::publish(&rig.committed, recorded(9));
    let (status, body) = get(
        &rig,
        "/_cluster/state/version?local=true&master_timeout=1s&cluster_manager_timeout=1s",
    );
    assert_eq!(status, 400, "{body}");
    assert!(
        body.contains("Please only use one of the request parameters"),
        "{body}"
    );
    let (status, body) = get(
        &rig,
        "/_cluster/health?local=true&cluster_manager_timeout=soon",
    );
    assert_eq!(status, 400, "{body}");
    assert_eq!(
        get(&rig, "/_cluster/health?local=true&master_timeout=10s").0,
        200
    );
}

#[path = "routing_tests.rs"]
mod routing;
