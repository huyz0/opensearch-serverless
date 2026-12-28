//! The pre-vote messages against the bytes 3.10.0 wrote
//! (`tests/fixtures/messages.txt`, recorded by `ManagerRecordings.java`):
//! each decodes to the expected value and encodes back to the same bytes.

use std::net::{IpAddr, Ipv4Addr};

use oss_stock_coordination::wire::{decode, encode};
use oss_stock_manager::prevote::node_text;
use oss_stock_manager::{PreVoteAnswerer, PreVoteRequest, PreVoteResponse};
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::stream::TaskId;
use oss_transport::version::WireVersion;

fn fixture(name: &str) -> Vec<u8> {
    let text = include_str!("../fixtures/messages.txt");
    let hex = text
        .lines()
        .find_map(|line| {
            line.strip_prefix(name)
                .and_then(|rest| rest.strip_prefix(' '))
        })
        .unwrap_or_else(|| panic!("no fixture {name}"));
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex"))
        .collect()
}

fn text(name: &str) -> String {
    String::from_utf8(fixture(name)).expect("utf-8")
}

fn node(name: &str, last: u8, port: i32, manager: bool) -> DiscoveryNode {
    DiscoveryNode {
        name: name.to_owned(),
        id: format!("{name}-id"),
        ephemeral_id: format!("{name}-eph"),
        host_name: format!("host-{name}"),
        host_address: format!("10.0.0.{last}"),
        address: TransportAddress {
            ip: IpAddr::V4(Ipv4Addr::new(10, 0, 0, last)),
            host: format!("10.0.0.{last}"),
            port,
        },
        stream_address: None,
        attributes: if manager {
            Vec::new()
        } else {
            vec![("oss_storage_hybrid".to_owned(), "true".to_owned())]
        },
        roles: if manager {
            vec![NodeRole::new("cluster_manager", "m", false)]
        } else {
            vec![NodeRole::data(), NodeRole::ingest()]
        },
        version: WireVersion::SHELL,
    }
}

fn round_trips<T: PartialEq + std::fmt::Debug>(
    name: &str,
    expected: &T,
    read: impl Fn(&mut oss_transport::stream::Input<'_>) -> Result<T, oss_transport::WireError>,
    write: impl Fn(&T, &mut oss_transport::stream::Output<'_>) -> Result<(), oss_transport::WireError>,
) {
    let bytes = fixture(name);
    let decoded = decode(&bytes, "a fixture", |i| read(i)).expect(name);
    assert_eq!(&decoded, expected, "{name}");
    assert_eq!(
        encode(1 << 16, |o| write(expected, o)).expect(name),
        bytes,
        "{name}"
    );
}

#[test]
fn pre_vote_requests() {
    let mut request = PreVoteRequest {
        parent: TaskId::EMPTY,
        source: node("m1", 1, 9300, true),
        current_term: 7,
    };
    round_trips(
        "pre_vote_request",
        &request,
        PreVoteRequest::read,
        PreVoteRequest::write,
    );
    request.parent = TaskId {
        task: Some(("m1-id".to_owned(), 42)),
    };
    round_trips(
        "pre_vote_request_with_parent",
        &request,
        PreVoteRequest::read,
        PreVoteRequest::write,
    );
}

#[test]
fn pre_vote_response() {
    let response = PreVoteResponse {
        current_term: 7,
        last_accepted_term: 6,
        last_accepted_version: 31,
    };
    round_trips(
        "pre_vote_response",
        &response,
        PreVoteResponse::read,
        PreVoteResponse::write,
    );
}

#[test]
fn the_refusal_and_node_text_are_the_javas() {
    assert_eq!(
        node_text(&node("m1", 1, 9300, true)),
        text("manager_node_text")
    );
    let mut answerer = PreVoteAnswerer::default();
    answerer.update(PreVoteResponse::default(), Some(node("m1", 1, 9300, true)));
    let refused = answerer
        .answer(&PreVoteRequest {
            parent: TaskId::EMPTY,
            source: node("r1", 7, 9301, false),
            current_term: 9,
        })
        .unwrap_err();
    assert_eq!(refused.message, text("pre_vote_leader_text"));
}
