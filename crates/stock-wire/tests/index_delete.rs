//! `indices:admin/delete` as stock 3.10.0's own classes write it
//! (`fixtures/delete-index.txt`, recorded by `DeleteIndexRecordings.java`).

use oss_stock_wire::common::TimeValue;
use oss_stock_wire::index_delete::{ACTION, DeleteIndexRequest};
use oss_stock_wire::search::context::IndicesOptions;
use oss_transport::stream::{Input, Output};

fn row(desc: &str) -> Vec<u8> {
    let hex = include_str!("fixtures/delete-index.txt")
        .lines()
        .find_map(|line| {
            let parts: Vec<&str> = line.split('\t').collect();
            (parts[1] == desc).then(|| parts[2])
        })
        .unwrap_or_else(|| panic!("no {desc} row"));
    hex.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn read(desc: &str) -> DeleteIndexRequest {
    let bytes = row(desc);
    let request = DeleteIndexRequest::read(&mut Input::new(&bytes)).unwrap();
    let mut out = Vec::new();
    request.write(&mut Output::new(&mut out, 1 << 16)).unwrap();
    assert_eq!(out, bytes, "{desc} writes back byte for byte");
    request
}

#[test]
fn a_plain_delete_is_the_default_request() {
    assert_eq!(ACTION, "indices:admin/delete");
    assert_eq!(read("plain"), DeleteIndexRequest::new(vec!["logs".into()]));
}

#[test]
fn a_forwarded_delete_carries_its_parent_time_outs_and_options() {
    let request = read("forwarded");
    assert_eq!(request.indices, ["logs-*", "-logs-keep"]);
    assert_eq!(
        request.parent.task,
        Some(("bWFuYWdlci0wMDAwMDAwMQ".to_owned(), 42))
    );
    assert_eq!(
        request.timeout,
        TimeValue {
            duration: 5,
            unit: 3
        }
    );
    assert_eq!(
        request.cluster_manager_timeout,
        TimeValue {
            duration: 1,
            unit: 4
        }
    );
    assert_eq!(
        request.options,
        IndicesOptions {
            options: 0b0110,
            expand_wildcards: 0b11,
        }
    );
}

#[test]
fn no_ack_wait_is_minus_one() {
    let request = read("no_ack_wait");
    assert_eq!(request.timeout, TimeValue::millis(-1));
    assert_eq!(request.options.options, 0b1111);
}

#[test]
fn bytes_left_over_are_refused() {
    let mut bytes = row("plain");
    bytes.push(0);
    assert!(DeleteIndexRequest::read(&mut Input::new(&bytes)).is_err());
}
