//! `cluster:monitor/state` as stock 3.10.0's own classes write it
//! (`fixtures/cluster-state.txt`, from `ClusterStateRecordings.java`).

use oss_stock_wire::Error;
use oss_stock_wire::cluster_state::{ClusterStateRequest, write_response};
use oss_stock_wire::common::TimeValue;
use oss_stock_wire::search::context::IndicesOptions;
use oss_transport::stream::{Input, Output, TaskId};

fn row(kind: &str, desc: &str) -> Vec<u8> {
    let text = include_str!("fixtures/cluster-state.txt");
    let hex = text
        .lines()
        .find_map(|line| {
            let mut parts = line.split('\t');
            (parts.next() == Some(kind) && parts.next() == Some(desc)).then(|| parts.next())
        })
        .flatten()
        .unwrap_or_else(|| panic!("no {kind} {desc} row"));
    hex.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn read_back(desc: &str) -> ClusterStateRequest {
    let bytes = row("request", desc);
    let request = ClusterStateRequest::read(&mut Input::new(&bytes)).unwrap();
    let mut out = Vec::new();
    request.write(&mut Output::new(&mut out, 1 << 16)).unwrap();
    assert_eq!(out, bytes, "{desc} writes back byte for byte");
    request
}

const THIRTY_SECONDS: TimeValue = TimeValue {
    duration: 30,
    unit: 3,
};
const ONE_MINUTE: TimeValue = TimeValue {
    duration: 1,
    unit: 4,
};
/// `IndicesOptions.lenientExpandOpen()`, the request's default.
const LENIENT_EXPAND_OPEN: IndicesOptions = IndicesOptions {
    options: 0b101,
    expand_wildcards: 0b1,
};

fn everything() -> ClusterStateRequest {
    ClusterStateRequest {
        parent: TaskId::EMPTY,
        cluster_manager_timeout: THIRTY_SECONDS,
        local: false,
        routing_table: true,
        nodes: true,
        metadata: true,
        blocks: true,
        customs: true,
        indices: vec![],
        options: LENIENT_EXPAND_OPEN,
        wait_for_timeout: ONE_MINUTE,
        wait_for_metadata_version: None,
    }
}

#[test]
fn the_default_request_asks_for_everything() {
    assert_eq!(read_back("everything"), everything());
}

#[test]
fn each_part_reads_as_its_own_flag() {
    let cleared = ClusterStateRequest {
        routing_table: false,
        nodes: false,
        metadata: false,
        blocks: false,
        customs: false,
        ..everything()
    };
    assert_eq!(read_back("nothing"), cleared);
    assert_eq!(
        read_back("customs"),
        ClusterStateRequest {
            customs: true,
            ..cleared.clone()
        }
    );
    assert_eq!(
        read_back("nodes_and_blocks"),
        ClusterStateRequest {
            nodes: true,
            blocks: true,
            ..cleared.clone()
        }
    );
    assert_eq!(
        read_back("routing_of_pattern"),
        ClusterStateRequest {
            routing_table: true,
            indices: vec!["l*".to_owned()],
            ..cleared.clone()
        }
    );
    assert_eq!(
        read_back("nodes_of_missing"),
        ClusterStateRequest {
            nodes: true,
            indices: vec!["missing".to_owned()],
            ..cleared
        }
    );
}

#[test]
fn a_parent_timeout_and_index_read_back() {
    let request = read_back("metadata_of_logs");
    assert_eq!(
        request.parent.task,
        Some(("bWFuYWdlci0wMDAwMDAwMQ".to_owned(), 42))
    );
    assert_eq!(
        request.cluster_manager_timeout,
        TimeValue {
            duration: 45,
            unit: 3
        }
    );
    assert!(request.metadata && !request.routing_table && !request.nodes);
    assert_eq!(request.indices, vec!["logs".to_owned()]);
}

#[test]
fn a_wait_for_a_metadata_version_reads_back() {
    let request = read_back("wait_for_version_local");
    assert!(request.local);
    assert_eq!(request.wait_for_metadata_version, Some(3));
    assert_eq!(
        request.wait_for_timeout,
        TimeValue {
            duration: 5,
            unit: 3
        }
    );
    // `IndicesOptions.strictExpandOpen()`: allow no indices, expand open.
    assert_eq!(
        request.options,
        IndicesOptions {
            options: 0b100,
            expand_wildcards: 0b1,
        }
    );
}

#[test]
fn a_request_with_bytes_left_over_is_refused() {
    let mut bytes = row("request", "everything");
    bytes.push(0);
    assert!(ClusterStateRequest::read(&mut Input::new(&bytes)).is_err());
    let truncated = &row("request", "wait_for_version_local")[..24];
    assert!(ClusterStateRequest::read(&mut Input::new(truncated)).is_err());
}

#[test]
fn a_wait_that_ran_out_writes_as_java_does() {
    let mut out = Vec::new();
    write_response(
        &mut Output::new(&mut out, 1 << 16),
        "fixtures",
        None,
        true,
    )
    .unwrap();
    assert_eq!(out, row("response", "timed_out"));
}

#[test]
fn an_answer_writes_the_name_the_state_and_no_time_out() {
    for desc in ["nothing", "everything", "metadata_of_logs"] {
        let java = row("response", desc);
        // The name, a present flag, then the state up to the final flag.
        let state = &java[10..java.len() - 1];
        let mut out = Vec::new();
        let mut write = |out: &mut Output<'_>| -> Result<(), Error> {
            out.bytes(state)?;
            Ok(())
        };
        write_response(
            &mut Output::new(&mut out, 1 << 16),
            "fixtures",
            Some(&mut write),
            false,
        )
        .unwrap();
        assert_eq!(out, java, "{desc}");
    }
}

#[test]
fn a_state_writer_that_fails_fails_the_answer() {
    let mut out = Vec::new();
    let mut write = |_: &mut Output<'_>| -> Result<(), Error> {
        Err(Error::malformed("a cluster state", "past the frame"))
    };
    let answer = write_response(
        &mut Output::new(&mut out, 1 << 16),
        "fixtures",
        Some(&mut write),
        false,
    );
    assert!(answer.is_err());
}
