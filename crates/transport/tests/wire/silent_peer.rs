//! A host that accepts a connection and never answers its handshake: given
//! up within the connect timeout as unreached, since no byte of the request
//! went out, not held for the caller's whole deadline as a timeout.

use std::net::TcpListener;
use std::time::{Duration, Instant};

use oss_transport::client::{CallError, Client, ClientConfig, PeerId};

use crate::support::*;

#[test]
fn a_peer_that_accepts_and_never_answers_is_unreached_within_the_connect_timeout() {
    // Listening, never accepting: the kernel completes the connect.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        ClientConfig {
            connect_timeout: Duration::from_millis(300),
            ..ClientConfig::default()
        },
        budget(),
    );
    let peer = PeerId {
        address: listener.local_addr().unwrap(),
        ephemeral_id: None,
        zone: None,
    };
    let started = Instant::now();
    let failed = client.call(&peer, call("test:echo", false, 5_000), |_| Ok(()));
    let took = started.elapsed();
    assert!(matches!(failed, Err(CallError::Unreached)), "{failed:?}");
    assert!(took < Duration::from_secs(2), "{took:?}");
    assert_eq!(client.sockets(), 0);
}

#[test]
fn calls_waiting_on_an_open_to_such_a_peer_fail_with_it_not_one_connect_timeout_each() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = Client::new(
        ClientConfig {
            connections_per_peer: 1,
            connect_timeout: Duration::from_millis(300),
            ..ClientConfig::default()
        },
        budget(),
    );
    let peer = PeerId {
        address: listener.local_addr().unwrap(),
        ephemeral_id: None,
        zone: None,
    };
    let started = Instant::now();
    let failed: Vec<_> = std::thread::scope(|s| {
        let calls: Vec<_> = (0..6)
            .map(|_| s.spawn(|| client.call(&peer, call("test:echo", false, 5_000), |_| Ok(()))))
            .collect();
        calls.into_iter().map(|c| c.join().unwrap()).collect()
    });
    let took = started.elapsed();
    assert!(
        failed
            .iter()
            .all(|f| matches!(f, Err(CallError::Unreached))),
        "{failed:?}"
    );
    // One open waited out; six in turn would take 1.8 s.
    assert!(took < Duration::from_millis(1_200), "{took:?}");
}
