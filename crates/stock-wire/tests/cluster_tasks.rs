//! `cluster:monitor/task` against what 3.10.0 writes
//! (`fixtures/pending-tasks.txt`).

use oss_stock_wire::cluster_tasks::{
    MAX_TASKS, PendingClusterTask, PendingClusterTasksRequest, PendingClusterTasksResponse,
};
use oss_transport::stream::{Input, Output};

fn row(kind: &str, description: &str) -> Vec<u8> {
    let text = include_str!("fixtures/pending-tasks.txt");
    let hex = text
        .lines()
        .find_map(|line| {
            let mut parts = line.split('\t');
            (parts.next() == Some(kind) && parts.next() == Some(description))
                .then(|| parts.next())
                .flatten()
        })
        .unwrap_or_else(|| panic!("no row {kind} {description}"));
    hex.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn written(write: impl FnOnce(&mut Output<'_>)) -> Vec<u8> {
    let mut bytes = Vec::new();
    write(&mut Output::new(&mut bytes, 1 << 20));
    bytes
}

#[test]
fn requests_read_and_write_as_the_java_does() {
    for description in ["plain", "parent_timeout_local"] {
        let bytes = row("request", description);
        let read = PendingClusterTasksRequest::read(&mut Input::new(&bytes)).unwrap();
        assert_eq!(read.local, description != "plain");
        assert_eq!(written(|o| read.write(o).unwrap()), bytes, "{description}");
    }
}

#[test]
fn responses_read_and_write_as_the_java_does() {
    let bytes = row("response", "two");
    let read = PendingClusterTasksResponse::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(
        read.tasks,
        [
            PendingClusterTask {
                insert_order: 7,
                priority: 1,
                source: "create-index [logs], cause [api]".to_owned(),
                time_in_queue: 1234,
                executing: true,
                time_in_execution: 56,
            },
            PendingClusterTask {
                insert_order: 300,
                priority: 5,
                source: "cluster_reroute(später)".to_owned(),
                time_in_queue: 99_000_000_000,
                executing: false,
                time_in_execution: 0,
            },
        ]
    );
    assert_eq!(written(|o| read.write(o).unwrap()), bytes);
    let empty = row("response", "empty");
    let none = PendingClusterTasksResponse::read(&mut Input::new(&empty)).unwrap();
    assert!(none.tasks.is_empty());
    assert_eq!(written(|o| none.write(o).unwrap()), empty);
}

#[test]
fn a_priority_past_languid_or_bytes_left_over_are_refused() {
    let mut bytes = row("response", "two");
    // The first task's priority byte follows the count and its insert order.
    bytes[2] = 6;
    assert!(PendingClusterTasksResponse::read(&mut Input::new(&bytes)).is_err());
    bytes[2] = 5;
    assert!(PendingClusterTasksResponse::read(&mut Input::new(&bytes)).is_ok());
    bytes.push(0);
    assert!(PendingClusterTasksResponse::read(&mut Input::new(&bytes)).is_err());
}

#[test]
fn tasks_past_the_bound_are_refused_and_up_to_it_read() {
    let task = PendingClusterTask {
        insert_order: 0,
        priority: 3,
        source: String::new(),
        time_in_queue: 0,
        executing: false,
        time_in_execution: 0,
    };
    let mut answer = PendingClusterTasksResponse {
        tasks: vec![task.clone(); MAX_TASKS],
    };
    let mut bytes = Vec::new();
    answer.write(&mut Output::new(&mut bytes, 1 << 26)).unwrap();
    let read = PendingClusterTasksResponse::read(&mut Input::new(&bytes)).unwrap();
    assert_eq!(read.tasks.len(), MAX_TASKS, "at the bound");
    answer.tasks.push(task);
    let mut bytes = Vec::new();
    answer.write(&mut Output::new(&mut bytes, 1 << 26)).unwrap();
    assert!(
        PendingClusterTasksResponse::read(&mut Input::new(&bytes)).is_err(),
        "past it"
    );
}
