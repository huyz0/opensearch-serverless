//! `indices:admin/mapping/auto_put` and `indices:admin/mapping/put` as a
//! stock 3.10.0 node sent them to its manager, and the manager's answers
//! (`fixtures/mapping.txt`).

use oss_stock_wire::common::TimeValue;
use oss_stock_wire::index_settings::read_acknowledged;
use oss_stock_wire::mapping::{PutMappingRequest, write_acknowledged};
use oss_stock_wire::shard::Index;
use oss_transport::stream::{Input, Output};

fn row(kind: &str) -> Vec<u8> {
    let text = include_str!("fixtures/mapping.txt");
    let hex = text
        .lines()
        .find_map(|line| {
            let mut parts = line.split('\t');
            (parts.next() == Some(kind)).then(|| parts.nth(1).unwrap_or(""))
        })
        .unwrap_or_else(|| panic!("no {kind} row"));
    hex.as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

fn read_back(kind: &str) -> PutMappingRequest {
    let bytes = row(kind);
    let request = PutMappingRequest::read(&mut Input::new(&bytes)).unwrap();
    let mut out = Vec::new();
    request.write(&mut Output::new(&mut out, 1 << 16)).unwrap();
    assert_eq!(out, bytes, "{kind} writes back byte for byte");
    request
}

#[test]
fn a_data_nodes_auto_put_names_one_concrete_index_and_waits_for_no_ack() {
    let request = read_back("auto_put_request");
    assert!(request.indices.is_empty());
    let index = request.concrete_index.clone().unwrap();
    assert_eq!(index.name, "map-fx");
    assert_eq!(index.uuid.len(), 22);
    assert_eq!(
        request.timeout,
        TimeValue {
            duration: 0,
            unit: 2
        }
    );
    assert_eq!(
        request.cluster_manager_timeout,
        TimeValue {
            duration: 30,
            unit: 3
        }
    );
    assert!(
        request
            .source
            .starts_with(r#"{"_doc":{"properties":{"n":{"type":"long"}"#)
    );
    assert_eq!(request.origin.as_deref(), Some(""));
    assert!(!request.write_index_only);
    assert_eq!(request.validation_failure(), None);
}

#[test]
fn a_put_names_index_expressions_with_the_rest_defaults() {
    let request = read_back("put_request");
    assert_eq!(request.indices, ["map-fx"]);
    assert_eq!(request.concrete_index, None);
    assert_eq!(
        request.source,
        r#"{"properties":{"k":{"ignore_above":10,"type":"keyword"}}}"#
    );
    let conflict = read_back("put_conflict_request");
    assert_eq!(
        conflict.timeout,
        TimeValue {
            duration: 5,
            unit: 3
        }
    );
    assert_eq!(
        conflict.cluster_manager_timeout,
        TimeValue {
            duration: 7,
            unit: 3
        }
    );
}

#[test]
fn the_answers_are_one_boolean() {
    for (kind, acknowledged) in [("auto_put_answer", false), ("put_answer", true)] {
        let bytes = row(kind);
        assert_eq!(
            read_acknowledged(&mut Input::new(&bytes)).unwrap(),
            acknowledged
        );
        let mut out = Vec::new();
        write_acknowledged(&mut Output::new(&mut out, 16), acknowledged).unwrap();
        assert_eq!(out, bytes);
    }
}

#[test]
fn validation_reports_an_empty_source_and_both_index_forms_in_order() {
    let mut request = read_back("put_request");
    request.source.clear();
    request.concrete_index = Some(Index {
        name: "i".to_owned(),
        uuid: "u".to_owned(),
    });
    request.indices.push("j".to_owned());
    assert_eq!(
        request.validation_failure().unwrap(),
        "Validation Failed: 1: mapping source is empty;2: either concrete index or unresolved \
         indices can be set, concrete index: [[i/u]] and indices: [map-fx, j];"
    );
}

#[test]
fn a_request_cut_short_or_with_bytes_left_is_refused() {
    let bytes = row("put_request");
    assert!(PutMappingRequest::read(&mut Input::new(&bytes[..bytes.len() - 1])).is_err());
    let mut longer = bytes.clone();
    longer.push(0);
    assert!(PutMappingRequest::read(&mut Input::new(&longer)).is_err());
}
