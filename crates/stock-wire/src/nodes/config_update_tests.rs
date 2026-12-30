//! The security plugin's config update request and answer, written and read
//! back in the shapes its 3.10.0.0 classes use.

use std::net::{IpAddr, Ipv4Addr};

use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;

use super::{ConfigUpdateNodeRequest, ConfigUpdateNodeResponse};
use crate::nodes::request::NodesHeader;

fn node() -> DiscoveryNode {
    DiscoveryNode {
        name: "rust-1".into(),
        id: "cnVzdC1tZW1iZXItMDAwMQ".into(),
        ephemeral_id: "ZXBoZW1lcmFsLTAwMDAwMQ".into(),
        host_name: "127.0.0.1".into(),
        host_address: "127.0.0.1".into(),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::LOCALHOST),
            host: "127.0.0.1".into(),
            port: 19310,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

fn written(write: impl FnOnce(&mut Output<'_>) -> Result<(), crate::Error>) -> Vec<u8> {
    let mut buf = Vec::new();
    write(&mut Output::new(&mut buf, 1 << 20)).expect("written");
    buf
}

#[test]
fn a_request_reads_back_with_and_without_entity_names() {
    for entity_names in [None, Some(vec!["u-1".to_owned()])] {
        let request = ConfigUpdateNodeRequest {
            header: NodesHeader {
                parent: TaskId::default(),
                inner_parent: TaskId::default(),
                node_ids: Vec::new(),
                concrete_nodes: None,
                timeout: None,
            },
            config_types: vec!["internalusers".to_owned(), "roles".to_owned()],
            entity_names,
        };
        let bytes = written(|out| request.write(out, WireVersion::SHELL));
        let read = ConfigUpdateNodeRequest::read(&mut Input::new(&bytes), WireVersion::SHELL)
            .expect("read");
        assert_eq!(read, request);
    }
}

#[test]
fn a_request_with_bytes_left_or_cut_short_is_refused() {
    let request = ConfigUpdateNodeRequest {
        config_types: vec!["config".to_owned()],
        ..ConfigUpdateNodeRequest::default()
    };
    let mut bytes = written(|out| request.write(out, WireVersion::SHELL));
    bytes.push(0);
    assert!(ConfigUpdateNodeRequest::read(&mut Input::new(&bytes), WireVersion::SHELL).is_err());
    bytes.truncate(bytes.len().saturating_sub(2));
    assert!(ConfigUpdateNodeRequest::read(&mut Input::new(&bytes), WireVersion::SHELL).is_err());
}

#[test]
fn an_answer_is_the_node_the_types_and_an_optional_message() {
    for message in [None, Some("not reloaded".to_owned())] {
        let answer = ConfigUpdateNodeResponse {
            node: node(),
            updated: vec!["internalusers".to_owned()],
            message,
        };
        let bytes = written(|out| answer.write(out));
        let read = ConfigUpdateNodeResponse::read(&mut Input::new(&bytes)).expect("read");
        assert_eq!(read, answer);
    }
}

#[test]
fn a_2_19_sender_sends_no_entity_names() {
    let request = ConfigUpdateNodeRequest {
        config_types: vec!["roles".to_owned()],
        entity_names: Some(vec!["dropped".to_owned()]),
        ..ConfigUpdateNodeRequest::default()
    };
    let bytes = written(|out| request.write(out, WireVersion::MIN_COMPAT));
    let newer = written(|out| request.write(out, WireVersion::SHELL));
    assert!(bytes.len() < newer.len(), "the names are left out");
    let read = ConfigUpdateNodeRequest::read(&mut Input::new(&bytes), WireVersion::MIN_COMPAT)
        .expect("read");
    assert_eq!(read.config_types, ["roles"]);
    assert_eq!(read.entity_names, None);
}
