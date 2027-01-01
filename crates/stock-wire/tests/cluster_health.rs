//! `cluster:monitor/health` as a stock 3.10.0 node sent it to its manager,
//! and the manager's answers (`fixtures/cluster-health.txt`).

use oss_stock_wire::cluster_health::{ClusterHealthRequest, ClusterHealthResponse, level};
use oss_stock_wire::common::TimeValue;
use oss_transport::stream::{Input, Output};

fn rows() -> impl Iterator<Item = (&'static str, Vec<u8>)> {
    include_str!("fixtures/cluster-health.txt")
        .lines()
        .map(|line| {
            let mut parts = line.split('\t');
            let kind = parts.next().unwrap();
            let hex = parts.nth(1).unwrap();
            let bytes = hex
                .as_bytes()
                .chunks(2)
                .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
                .collect();
            (kind, bytes)
        })
}

fn row(kind: &str) -> Vec<u8> {
    rows()
        .find(|(k, _)| *k == kind)
        .unwrap_or_else(|| panic!("no {kind} row"))
        .1
}

#[test]
fn every_recorded_message_reads_and_writes_back_byte_for_byte() {
    let mut seen = 0;
    for (kind, bytes) in rows() {
        let mut out = Vec::new();
        let mut output = Output::new(&mut out, 1 << 16);
        if kind.starts_with("health_request") {
            ClusterHealthRequest::read(&mut Input::new(&bytes))
                .unwrap()
                .write(&mut output)
                .unwrap();
        } else {
            ClusterHealthResponse::read(&mut Input::new(&bytes))
                .unwrap()
                .write(&mut output)
                .unwrap();
        }
        assert_eq!(out, bytes, "{kind}");
        seen += 1;
    }
    assert_eq!(seen, 10);
}

#[test]
fn the_recorded_requests_carry_what_the_rest_call_asked() {
    let default =
        ClusterHealthRequest::read(&mut Input::new(&row("health_request_default"))).unwrap();
    assert!(default.indices.is_empty());
    assert_eq!(
        default.timeout,
        TimeValue {
            duration: 30,
            unit: 3
        }
    );
    assert_eq!(default.level, level::CLUSTER);
    assert!(default.apply_level_at_transport_layer);
    assert_eq!(default.wait_for_active_shards, 0, "ActiveShardCount.NONE");
    let shards =
        ClusterHealthRequest::read(&mut Input::new(&row("health_request_shards"))).unwrap();
    assert_eq!(shards.indices, ["hx"]);
    assert_eq!(shards.level, level::SHARDS);
    assert_eq!(shards.wait_for_status, Some(0), "green");
    let waits = ClusterHealthRequest::read(&mut Input::new(&row("health_request_waits"))).unwrap();
    assert_eq!(waits.wait_for_nodes, ">=3");
    assert_eq!(waits.wait_for_active_shards, -1, "all");
    assert_eq!(waits.wait_for_events, Some(5), "languid");
    assert!(waits.wait_for_no_relocating_shards && waits.wait_for_no_initializing_shards);
    let options =
        ClusterHealthRequest::read(&mut Input::new(&row("health_request_options"))).unwrap();
    assert_eq!(
        options.cluster_manager_timeout,
        TimeValue {
            duration: 7,
            unit: 3
        }
    );
    let active =
        ClusterHealthRequest::read(&mut Input::new(&row("health_request_active"))).unwrap();
    assert_eq!(active.wait_for_active_shards, 2);
}

#[test]
fn the_recorded_answers_carry_the_cluster_health() {
    let default =
        ClusterHealthResponse::read(&mut Input::new(&row("health_response_default"))).unwrap();
    assert_eq!(default.cluster_name, "oss-stock-rig");
    assert_eq!(default.status, 1, "yellow");
    assert_eq!(
        (
            default.state.active_primaries,
            default.state.active,
            default.state.unassigned
        ),
        (3, 7, 1)
    );
    assert!(
        default.state.indices.is_empty(),
        "the cluster level, applied by the manager"
    );
    assert!((default.state.active_shards_percent - 87.5).abs() < f64::EPSILON);
    let shards =
        ClusterHealthResponse::read(&mut Input::new(&row("health_response_shards"))).unwrap();
    assert_eq!(shards.state.indices.len(), 1);
    assert_eq!(shards.state.indices[0].index, "hx");
    assert_eq!(shards.state.indices[0].shards.len(), 2);
    let waits =
        ClusterHealthResponse::read(&mut Input::new(&row("health_response_waits"))).unwrap();
    assert!(waits.timed_out);
    assert_eq!(waits.state.indices.len(), 2);
    assert!(
        waits.state.indices.iter().all(|i| i.shards.is_empty()),
        "the indices level"
    );
}

#[test]
fn a_truncated_or_padded_message_is_refused() {
    for kind in ["health_request_waits", "health_response_shards"] {
        let mut bytes = row(kind);
        bytes.push(0);
        let padded = if kind.contains("request") {
            ClusterHealthRequest::read(&mut Input::new(&bytes)).is_err()
        } else {
            ClusterHealthResponse::read(&mut Input::new(&bytes)).is_err()
        };
        assert!(padded, "{kind} padded");
        bytes.truncate(bytes.len() - 3);
        let short = if kind.contains("request") {
            ClusterHealthRequest::read(&mut Input::new(&bytes)).is_err()
        } else {
            ClusterHealthResponse::read(&mut Input::new(&bytes)).is_err()
        };
        assert!(short, "{kind} short");
    }
}

#[test]
fn shards_past_the_bound_are_refused_and_up_to_it_read() {
    use oss_stock_wire::cluster_health::{IndexHealth, MAX_ENTRIES, ShardHealth};
    let mut answer =
        ClusterHealthResponse::read(&mut Input::new(&row("health_response_shards"))).unwrap();
    let shard = answer.state.indices[0].shards[0].clone();
    let index: &mut IndexHealth = &mut answer.state.indices[0];
    index.shards = vec![ShardHealth { ..shard }; MAX_ENTRIES];
    let mut bytes = Vec::new();
    answer.write(&mut Output::new(&mut bytes, 1 << 26)).unwrap();
    let read = ClusterHealthResponse::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(
        read.state.indices[0].shards.len(),
        MAX_ENTRIES,
        "at the bound"
    );
    answer.state.indices[0].shards.push(shard);
    let mut bytes = Vec::new();
    answer.write(&mut Output::new(&mut bytes, 1 << 26)).unwrap();
    assert!(
        ClusterHealthResponse::read(&mut Input::new(&bytes)).is_err(),
        "past it"
    );
}
