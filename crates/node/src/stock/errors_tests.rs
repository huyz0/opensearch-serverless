use std::net::{IpAddr, Ipv4Addr};

use oss_stock_coordination::CallFailure;
use oss_stock_coordination::wire::{Rejection, RejectionKind};
use oss_transport::client::CallError;
use oss_transport::exception::{ExceptionKind, RemoteException};
use oss_transport::node::{DiscoveryNode, TransportAddress};
use oss_transport::stream::{Input, Output};
use oss_transport::version::WireVersion;

use super::{answer, failure};

fn local() -> DiscoveryNode {
    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    DiscoveryNode {
        name: "rust-1".into(),
        id: "id-1".into(),
        ephemeral_id: "eph-1".into(),
        host_name: ip.to_string(),
        host_address: ip.to_string(),
        address: TransportAddress {
            ip,
            host: ip.to_string(),
            port: 9300,
        },
        stream_address: None,
        attributes: Vec::new(),
        roles: Vec::new(),
        version: WireVersion::SHELL,
    }
}

/// The answer as a Java node reads it off the wire.
fn wire(exception: &RemoteException) -> RemoteException {
    let mut buf = Vec::new();
    exception
        .write(&mut Output::new(&mut buf, 1 << 20))
        .unwrap();
    let mut input = Input::new(&buf);
    let read = RemoteException::read(&mut input)
        .unwrap()
        .expect("an exception");
    assert_eq!(input.remaining(), 0, "every byte read");
    read
}

#[test]
fn every_rejection_crosses_the_wire_as_the_failure_it_is() {
    for kind in [
        RejectionKind::CoordinationState,
        RejectionKind::IncompatibleVersion,
        RejectionKind::IllegalArgument,
        RejectionKind::IllegalState,
    ] {
        let rejection = Rejection {
            kind,
            message: format!("refused as {kind:?}"),
        };
        // The transport wraps the answer as `OutboundHandler` does.
        let local = local();
        let sent = wire(&RemoteException::remote(
            &local.name,
            local.address,
            "internal:cluster/coordination/join",
            answer(rejection.clone()),
        ));
        assert_eq!(
            sent.kind,
            Some(ExceptionKind::OpenSearch(
                oss_transport::exception::ids::REMOTE_TRANSPORT
            )),
            "{kind:?} is wrapped as a remote transport exception"
        );
        assert_eq!(
            sent.action.as_deref(),
            Some("internal:cluster/coordination/join")
        );
        assert!(sent.root().complete, "{kind:?} read in full");
        assert_eq!(
            failure(CallError::Remote(sent)),
            (CallFailure::Remote(rejection), false),
            "{kind:?} reads back as itself"
        );
    }
}

#[test]
fn the_java_ids_of_each_rejection() {
    let ids = [
        (
            RejectionKind::CoordinationState,
            ExceptionKind::OpenSearch(150),
        ),
        (
            RejectionKind::IncompatibleVersion,
            ExceptionKind::OpenSearch(75),
        ),
        (RejectionKind::IllegalArgument, ExceptionKind::Jdk(6)),
        (RejectionKind::IllegalState, ExceptionKind::Jdk(14)),
    ];
    for (kind, id) in ids {
        let sent = answer(Rejection {
            kind,
            message: "m".into(),
        });
        assert_eq!(sent.kind, Some(id), "{kind:?}");
        assert!(sent.cause.is_none(), "no cause, as the Java's rejection");
    }
}

#[test]
fn an_unhealthy_node_and_transport_failures() {
    let unhealthy = RemoteException {
        kind: Some(ExceptionKind::OpenSearch(159)),
        message: Some("disk".into()),
        complete: true,
        ..RemoteException::default()
    };
    let wrapped = RemoteException::remote("java-1", local().address, "a", unhealthy);
    assert_eq!(
        failure(CallError::Remote(wrapped)),
        (CallFailure::Unhealthy, false)
    );
    // Local failures count toward the retries; the peer may be fine.
    for error in [CallError::Timeout, CallError::Busy, CallError::TooLarge] {
        assert_eq!(failure(error), (CallFailure::TimedOut, false));
    }
    // A connection gone fails a leader at once, as the Java's
    // ConnectTransportException does.
    for error in [
        CallError::Refused,
        CallError::Unreached,
        CallError::Io(std::io::ErrorKind::ConnectionReset),
        CallError::WrongPeer("version"),
        CallError::OtherVersion(oss_transport::version::WireVersion::MIN_COMPAT),
    ] {
        assert_eq!(failure(error), (CallFailure::Disconnected, true));
    }
}

#[test]
fn an_exception_no_rejection_names_is_an_illegal_state() {
    let other = RemoteException {
        kind: Some(ExceptionKind::OpenSearch(1)),
        message: None,
        complete: true,
        ..RemoteException::default()
    };
    assert_eq!(
        failure(CallError::Unauthorized(other)),
        (
            CallFailure::Remote(Rejection {
                kind: RejectionKind::IllegalState,
                message: String::new(),
            }),
            false
        )
    );
}
