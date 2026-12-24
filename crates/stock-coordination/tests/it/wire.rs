//! Every coordination message against the bytes OpenSearch 3.10.0's own
//! classes wrote (`tests/fixtures/messages.txt`, recorded by
//! `CoordinationRecordings.java`): each decodes to the expected value and
//! encodes back to the same bytes.
// ARITH: simulated times, counters and versions stay far below their types' bounds in a test.
#![allow(clippy::arithmetic_side_effects)]

use std::net::{IpAddr, Ipv4Addr};

use oss_stock_coordination::wire::{
    ApplyCommitRequest, FollowerCheckRequest, Join, JoinRequest, LeaderCheckRequest, PeersRequest,
    PeersResponse, Publication, PublishResponse, PublishWithJoinResponse, Rejection, RejectionKind,
    StartJoinRequest, decode, encode, read_state_payload, write_state_payload,
};
use oss_transport::WireError;
use oss_transport::node::{DiscoveryNode, NodeRole, TransportAddress};
use oss_transport::stream::{Input, Output, TaskId};
use oss_transport::version::WireVersion;

fn fixtures() -> Vec<(String, Vec<u8>)> {
    let text = include_str!("../fixtures/messages.txt");
    text.lines()
        .map(|line| {
            let (name, hex) = line.split_once(' ').expect("a row is a name and hex");
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).expect("hex"))
                .collect();
            (name.to_owned(), bytes)
        })
        .collect()
}

fn fixture(name: &str) -> Vec<u8> {
    fixtures()
        .into_iter()
        .find(|(n, _)| n == name)
        .unwrap_or_else(|| panic!("no fixture {name}"))
        .1
}

fn node(name: &str, last: u8, port: i32, manager: bool, with_attributes: bool) -> DiscoveryNode {
    let roles = if manager {
        vec![NodeRole::new("cluster_manager", "m", false)]
    } else {
        vec![NodeRole::data(), NodeRole::ingest()]
    };
    let attributes = if manager || !with_attributes {
        Vec::new()
    } else {
        vec![("oss_storage_hybrid".to_owned(), "true".to_owned())]
    };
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
        attributes,
        roles,
        version: WireVersion::SHELL,
    }
}

fn m1() -> DiscoveryNode {
    node("m1", 1, 9300, true, true)
}
fn m2() -> DiscoveryNode {
    node("m2", 2, 9300, true, true)
}
fn r1(with_attributes: bool) -> DiscoveryNode {
    node("r1", 7, 9301, false, with_attributes)
}

fn join() -> Join {
    Join {
        source: r1(true),
        target: m1(),
        term: 7,
        last_accepted_term: 6,
        last_accepted_version: 31,
    }
}

/// Decodes `name`'s bytes with `read`, compares with `expected`, and
/// encodes it back with `write` to the same bytes.
fn check<T: PartialEq + std::fmt::Debug>(
    name: &str,
    expected: T,
    read: fn(&mut Input<'_>) -> Result<T, WireError>,
    write: fn(&T, &mut Output<'_>) -> Result<(), WireError>,
) {
    let bytes = fixture(name);
    let decoded = decode(&bytes, "a fixture", read).unwrap();
    assert_eq!(decoded, expected, "{name} decodes");
    let encoded = encode(1 << 20, |out| write(&decoded, out)).unwrap();
    assert_eq!(encoded, bytes, "{name} encodes back");
}

#[test]
fn join_messages_match_the_java() {
    check("join", join(), Join::read, Join::write);
    check(
        "join_request_bare",
        JoinRequest {
            parent: TaskId::EMPTY,
            source: r1(true),
            minimum_term: 7,
            join: None,
        },
        JoinRequest::read,
        JoinRequest::write,
    );
    let with_join = JoinRequest {
        parent: TaskId {
            task: Some(("m1-id".to_owned(), 42)),
        },
        source: r1(true),
        minimum_term: 7,
        join: Some(join()),
    };
    assert_eq!(with_join.term(), 7);
    check(
        "join_request_with_join_and_parent",
        with_join,
        JoinRequest::read,
        JoinRequest::write,
    );
    check(
        "start_join",
        StartJoinRequest {
            parent: TaskId::EMPTY,
            source: m2(),
            term: 8,
        },
        StartJoinRequest::read,
        StartJoinRequest::write,
    );
}

#[test]
fn peers_messages_match_the_java() {
    check(
        "peers_request",
        PeersRequest {
            parent: TaskId::EMPTY,
            source: r1(false),
            known_peers: vec![m1(), m2()],
        },
        PeersRequest::read,
        PeersRequest::write,
    );
    check(
        "peers_response_leader",
        PeersResponse {
            cluster_manager: Some(m1()),
            known_peers: Vec::new(),
            term: 7,
        },
        PeersResponse::read,
        PeersResponse::write,
    );
    check(
        "peers_response_peers",
        PeersResponse {
            cluster_manager: None,
            known_peers: vec![m1(), m2()],
            term: 6,
        },
        PeersResponse::read,
        PeersResponse::write,
    );
}

#[test]
fn publication_answers_and_checks_match_the_java() {
    let accepted = PublishResponse {
        term: 7,
        version: 32,
    };
    check(
        "publish_response",
        accepted,
        PublishResponse::read,
        PublishResponse::write,
    );
    check(
        "publish_with_join_response_bare",
        PublishWithJoinResponse {
            publish: accepted,
            join: None,
        },
        PublishWithJoinResponse::read,
        PublishWithJoinResponse::write,
    );
    check(
        "publish_with_join_response_join",
        PublishWithJoinResponse {
            publish: accepted,
            join: Some(join()),
        },
        PublishWithJoinResponse::read,
        PublishWithJoinResponse::write,
    );
    check(
        "apply_commit",
        ApplyCommitRequest {
            parent: TaskId::EMPTY,
            source: m1(),
            term: 7,
            version: 32,
        },
        ApplyCommitRequest::read,
        ApplyCommitRequest::write,
    );
    check(
        "follower_check",
        FollowerCheckRequest {
            parent: TaskId::EMPTY,
            term: 7,
            sender: m1(),
        },
        FollowerCheckRequest::read,
        FollowerCheckRequest::write,
    );
    check(
        "leader_check",
        LeaderCheckRequest {
            parent: TaskId::EMPTY,
            sender: r1(false),
        },
        LeaderCheckRequest::read,
        LeaderCheckRequest::write,
    );
}

#[test]
fn a_java_publication_inflates_to_the_states_own_bytes() {
    let full = fixture("state_full_raw");
    let diff = fixture("state_diff_raw");
    let (parent, payload) = read_state_payload(&fixture("publish_full"), 1 << 20).unwrap();
    assert_eq!(parent, TaskId::EMPTY);
    let publication = Publication::from_payload(payload).unwrap();
    assert!(publication.is_full());
    assert_eq!(publication.state(), &full[..]);
    let (_, payload) = read_state_payload(&fixture("publish_diff"), 1 << 20).unwrap();
    let publication = Publication::from_payload(payload).unwrap();
    assert!(!publication.is_full());
    assert_eq!(publication.state(), &diff[..]);
    // A join validation carries the bare state, compressed since 2.9.0.
    let (_, state) = read_state_payload(&fixture("validate_compressed"), 1 << 20).unwrap();
    assert_eq!(state, full);
    let plain = fixture("validate_plain");
    let mut input = Input::new(&plain);
    assert_eq!(TaskId::read(&mut input).unwrap(), TaskId::EMPTY);
    assert_eq!(input.rest(), &full[..]);
}

#[test]
fn a_rust_publication_reads_back_and_its_size_is_bounded() {
    let full = fixture("state_full_raw");
    for publication in [Publication::full(&full), Publication::diff(&full)] {
        let body = encode(1 << 20, |out| {
            write_state_payload(out, &TaskId::EMPTY, publication.payload())
        })
        .unwrap();
        let (_, payload) = read_state_payload(&body, 1 << 20).unwrap();
        assert_eq!(Publication::from_payload(payload).unwrap(), publication);
        let small = read_state_payload(&body, 16).unwrap_err();
        assert!(matches!(small, WireError::TooLarge { .. }), "{small:?}");
    }
    // An uncompressed payload is read as is, and bounded too.
    let plain = encode(1 << 20, |out| {
        TaskId::EMPTY.write(out)?;
        out.bytes_reference(&[1, 9, 9])
    })
    .unwrap();
    let (_, payload) = read_state_payload(&plain, 3).unwrap();
    assert_eq!(
        Publication::from_payload(payload).unwrap(),
        Publication::full(&[9, 9])
    );
    assert!(read_state_payload(&plain, 2).is_err());
    assert!(Publication::from_payload(Vec::new()).is_err());
    assert!(Publication::from_payload(vec![2]).is_err());
}

#[test]
fn rejections_are_the_java_exceptions() {
    let rows = [
        (
            "rejected",
            RejectionKind::CoordinationState,
            "incoming term 6 does not match current term 7",
        ),
        (
            "incompatible",
            RejectionKind::IncompatibleVersion,
            "have no local cluster state",
        ),
        (
            "illegal_argument",
            RejectionKind::IllegalArgument,
            "unknown custom [x]",
        ),
        ("illegal_state", RejectionKind::IllegalState, "bad state"),
    ];
    for (name, kind, message) in rows {
        let expected = Rejection {
            kind,
            message: message.to_owned(),
        };
        check(name, expected, Rejection::read, Rejection::write);
    }
}

#[test]
fn rejection_reads_refuse_what_they_do_not_write() {
    let refused = |bytes: &[u8]| decode(bytes, "x", Rejection::read).unwrap_err();
    assert!(matches!(
        refused(&[0]),
        WireError::Malformed {
            reason: "no exception",
            ..
        }
    ));
    // An OpenSearch exception of another id, and a JDK key not written.
    assert!(matches!(refused(&[1, 0, 4]), WireError::Malformed { .. }));
    assert!(matches!(refused(&[1, 9]), WireError::Malformed { .. }));
    // With a cause, and with a stack frame.
    assert!(matches!(
        refused(&[1, 14, 0, 1]),
        WireError::Malformed {
            reason: "an exception with a cause",
            ..
        }
    ));
    assert!(matches!(
        refused(&[1, 14, 0, 0, 1]),
        WireError::Malformed {
            reason: "an exception with stack frames or extras",
            ..
        }
    ));
}

/// Every message type's reader over a fixture's bytes.
fn read_any(name: &str, bytes: &[u8]) -> bool {
    let ok = |r: Result<(), WireError>| r.is_ok();
    match name {
        "join" => ok(decode(bytes, "x", Join::read).map(drop)),
        n if n.starts_with("join_request") => ok(decode(bytes, "x", JoinRequest::read).map(drop)),
        "start_join" => ok(decode(bytes, "x", StartJoinRequest::read).map(drop)),
        "peers_request" => ok(decode(bytes, "x", PeersRequest::read).map(drop)),
        n if n.starts_with("peers_response") => {
            ok(decode(bytes, "x", PeersResponse::read).map(drop))
        }
        "publish_response" => ok(decode(bytes, "x", PublishResponse::read).map(drop)),
        n if n.starts_with("publish_with") => {
            ok(decode(bytes, "x", PublishWithJoinResponse::read).map(drop))
        }
        "apply_commit" => ok(decode(bytes, "x", ApplyCommitRequest::read).map(drop)),
        "follower_check" => ok(decode(bytes, "x", FollowerCheckRequest::read).map(drop)),
        "leader_check" => ok(decode(bytes, "x", LeaderCheckRequest::read).map(drop)),
        n if n.starts_with("publish_") || n == "validate_compressed" => {
            ok(read_state_payload(bytes, 1 << 20).map(drop))
        }
        "rejected" | "incompatible" | "illegal_argument" | "illegal_state" => {
            ok(decode(bytes, "x", Rejection::read).map(drop))
        }
        _ => true,
    }
}

#[test]
fn truncated_or_damaged_messages_are_errors_never_panics() {
    let mut seed = 0x9e37_79b9_7f4a_7c15_u64;
    for (name, bytes) in fixtures() {
        if name.ends_with("_raw") || name == "validate_plain" {
            continue;
        }
        assert!(read_any(&name, &bytes), "{name} reads whole");
        for cut in 0..bytes.len() {
            assert!(
                !read_any(&name, &bytes[..cut]),
                "{name} cut at {cut} must fail"
            );
        }
        for _ in 0..200 {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            let mut damaged = bytes.clone();
            let at = usize::try_from(seed % bytes.len() as u64).unwrap();
            damaged[at] ^= u8::try_from((seed >> 32) % 255 + 1).unwrap();
            let _ = read_any(&name, &damaged);
        }
    }
}
